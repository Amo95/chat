//! A small GitHub-flavoured Markdown renderer for what agents write, carried over
//! from Gitflow without its image loading. It draws inline code in the monospace
//! font (GPUI highlights can't switch fonts, so text is built from runs) and
//! spaces blocks itself.
use super::ui::{col, row};
use crate::theme::Palette;
use gpui::prelude::FluentBuilder;
use gpui::*;
use markdown::mdast::{AlignKind, Node};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ops::Range,
    rc::Rc,
};

/// Parsed Markdown is stable across layout and paint redraws caused by
/// unrelated UI animation. This deliberately retains only a recent tail: a
/// long transcript cannot evict every message that is likely to be redrawn.
const PARSE_CACHE_BUCKETS: usize = 32;
const PARSE_CACHE_ENTRIES_PER_BUCKET: usize = 8;
const PARSE_CACHE_BYTES_PER_BUCKET: usize = 16 * 1024;
const CACHEABLE_MARKDOWN_BYTES: usize = 64 * 1024;
const TEXT_CACHE_ENTRIES: usize = 32;
const TEXT_CACHE_BYTES: usize = 128 * 1024;

struct ParsedMarkdown {
    id: SharedString,
    text: String,
    ast: Rc<Node>,
}

impl ParsedMarkdown {
    fn bytes(&self) -> usize {
        self.id.len() + self.text.len()
    }
}

struct TextCacheEntry {
    hash: u64,
    text: String,
    ast: Rc<Node>,
}

struct ParseCache {
    buckets: Vec<VecDeque<ParsedMarkdown>>,
    by_text: VecDeque<TextCacheEntry>,
}

impl Default for ParseCache {
    fn default() -> Self {
        Self {
            buckets: (0..PARSE_CACHE_BUCKETS).map(|_| VecDeque::new()).collect(),
            by_text: VecDeque::new(),
        }
    }
}

impl ParseCache {
    fn get_by_text(&mut self, hash: u64, text: &str) -> Option<Rc<Node>> {
        let index = self
            .by_text
            .iter()
            .position(|entry| entry.hash == hash && entry.text == text)?;
        let entry = self
            .by_text
            .remove(index)
            .expect("matching text cache entry exists");
        let ast = entry.ast.clone();
        self.by_text.push_back(entry);
        Some(ast)
    }

    fn put_by_text(&mut self, hash: u64, text: &str, ast: Rc<Node>) {
        if let Some(index) = self
            .by_text
            .iter()
            .position(|entry| entry.hash == hash && entry.text == text)
        {
            let entry = self
                .by_text
                .remove(index)
                .expect("matching text cache entry exists");
            self.by_text.push_back(entry);
            return;
        }
        self.by_text.push_back(TextCacheEntry {
            hash,
            text: text.to_string(),
            ast,
        });
        while self.by_text.len() > TEXT_CACHE_ENTRIES
            || (self.by_text.len() > 1
                && self.by_text.iter().map(|e| e.text.len()).sum::<usize>() > TEXT_CACHE_BYTES)
        {
            self.by_text
                .pop_front()
                .expect("text cache has an entry while over budget");
        }
    }
}

fn fnv1a_hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    })
}

fn cache_bucket(id: &str) -> usize {
    (fnv1a_hash(id) as usize) % PARSE_CACHE_BUCKETS
}

thread_local! {
    static PARSE_CACHE: RefCell<ParseCache> = RefCell::default();
    #[cfg(test)]
    static PARSE_COUNT: Cell<usize> = const { Cell::new(0) };
}

fn parse_markdown(text: &str) -> Result<Rc<Node>, ()> {
    #[cfg(test)]
    PARSE_COUNT.with(|count| count.set(count.get() + 1));
    markdown::to_mdast(text, &markdown::ParseOptions::gfm())
        .map(Rc::new)
        .map_err(|_| ())
}

fn parsed_markdown_by_text(text: &str) -> Result<Rc<Node>, ()> {
    if text.len() > CACHEABLE_MARKDOWN_BYTES {
        return parse_markdown(text);
    }

    let hash = fnv1a_hash(text);
    PARSE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(ast) = cache.get_by_text(hash, text) {
            return Ok(ast);
        }
        let ast = parse_markdown(text)?;
        cache.put_by_text(hash, text, ast.clone());
        Ok(ast)
    })
}

fn parsed_markdown(id: &SharedString, text: &str) -> Result<Rc<Node>, ()> {
    if text.len() > CACHEABLE_MARKDOWN_BYTES {
        return parse_markdown(text);
    }

    let hash = fnv1a_hash(text);
    PARSE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let bucket = cache_bucket(id);
        if let Some(index) = cache.buckets[bucket]
            .iter()
            .position(|entry| entry.id == *id && entry.text == text)
        {
            let entry = cache.buckets[bucket]
                .remove(index)
                .expect("matching cache entry exists");
            let ast = entry.ast.clone();
            cache.buckets[bucket].push_back(entry);
            return Ok(ast);
        }

        // Streaming text only needs its newest source under a render id; old
        // prefixes can never be shown again and would otherwise consume the
        // complete cache budget.
        while let Some(index) = cache.buckets[bucket]
            .iter()
            .position(|entry| entry.id == *id)
        {
            cache.buckets[bucket]
                .remove(index)
                .expect("matching render id exists");
        }

        let ast = if let Some(ast) = cache.get_by_text(hash, text) {
            ast
        } else {
            let ast = parse_markdown(text)?;
            cache.put_by_text(hash, text, ast.clone());
            ast
        };
        let entry = ParsedMarkdown {
            id: id.clone(),
            text: text.to_string(),
            ast: ast.clone(),
        };
        let entries = &mut cache.buckets[bucket];
        entries.push_back(entry);

        while entries.len() > PARSE_CACHE_ENTRIES_PER_BUCKET
            || (entries.len() > 1
                && entries.iter().map(ParsedMarkdown::bytes).sum::<usize>()
                    > PARSE_CACHE_BYTES_PER_BUCKET)
        {
            entries
                .pop_front()
                .expect("cache bucket has an entry while over budget");
        }
        Ok(ast)
    })
}

#[cfg(test)]
fn clear_parse_cache() {
    PARSE_CACHE.with(|cache| *cache.borrow_mut() = ParseCache::default());
    PARSE_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
fn parse_count() -> usize {
    PARSE_COUNT.with(Cell::get)
}

/// How source newlines inside a paragraph read: Markdown files treat them as
/// spaces; chat messages treat them as line breaks.
#[derive(Clone, Copy, PartialEq)]
pub enum Breaks {
    #[allow(dead_code)]
    Soft,
    Hard,
}

struct Ctx {
    id: SharedString,
    next: Cell<usize>,
    colors: Palette,
    mono: SharedString,
    mono_size: Pixels,
    breaks: Breaks,
    /// Where selections are tracked, and the block this text is.
    select: Option<(super::select::Shared, usize)>,
    segment: Cell<usize>,
    on_link: Option<OnLink>,
    /// Per-word opacity while a streaming reply reveals, and the next
    /// rendered word's index. `None` for everything else.
    fade: Option<super::reveal::Fade>,
    word: Cell<usize>,
}

/// What clicking a link does; without one, only web and mail links open.
pub type OnLink = std::rc::Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Whether `url` belongs in the browser (or mail client) rather than the app.
pub fn is_web(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:")
}

impl Ctx {
    /// Draw `styled` as `child`, selectable when the text is in the transcript.
    fn selectable(&self, layout: TextLayout, text: SharedString, child: AnyElement) -> AnyElement {
        let Some((state, block)) = &self.select else {
            return child;
        };
        let n = self.segment.get();
        self.segment.set(n + 1);
        let color = Hsla::from(rgb(self.colors.blue)).opacity(0.28);
        super::select::selectable(state, (*block, n), layout, text, child, color).into_any_element()
    }
    fn id(&self, what: &str) -> ElementId {
        let n = self.next.get();
        self.next.set(n + 1);
        ElementId::Name(format!("{}/{what}{n}", self.id).into())
    }
}

#[derive(Clone, Default)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: Option<String>,
    /// Inline file link with a leading file-kind icon and clean basename.
    file_badge: bool,
    /// Part of a mention chip, which draws its own background and border.
    chip: bool,
}

/// Space reserved before an inline file badge's basename for its 13px file-kind icon.
const FILE_LEAD: &str = "\u{a0}\u{a0}\u{a0}\u{a0}";

/// One paragraph's worth of styled text, with link ranges for click handling.
#[derive(Default)]
struct Inline {
    text: String,
    runs: Vec<(usize, Style)>,
    links: Vec<(Range<usize>, String)>,
    /// Mentions drawn as chips: their range and icon.
    chips: Vec<(Range<usize>, SharedString)>,
    /// Inline file links drawn with a leading tinted file-kind icon.
    file_badges: Vec<(Range<usize>, SharedString, super::file_kind::Tint)>,
    /// Local images, drawn below the text: as written, and where they are.
    images: Vec<(String, std::path::PathBuf)>,
    /// Whether file paths written as plain text become links.
    autolink: bool,
}

/// If `url` points to a local/workspace file (not http/https/mailto/chip), return
/// `(display_label, icon_path, tint)` for rendering an inline file badge.
fn file_badge_info(url: &str, custom_label: Option<&str>) -> Option<(String, SharedString, super::file_kind::Tint)> {
    if is_web(url) || url.starts_with("chip:") || url.starts_with('#') {
        return None;
    }
    let raw = url.strip_prefix("file://").unwrap_or(url);
    let raw_no_anchor = raw.split('#').next().unwrap_or(raw);
    let raw_no_query = raw_no_anchor.split('?').next().unwrap_or(raw_no_anchor);
    if raw_no_query.is_empty() || raw_no_query.contains("://") {
        return None;
    }
    // Strip trailing `:line` or `:line:col` / `:line-line` suffix to inspect filename.
    let mut clean = raw_no_query;
    let mut line_suffix = String::new();
    for _ in 0..2 {
        if let Some((head, tail)) = clean.rsplit_once(':')
            && !tail.is_empty()
            && tail.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        {
            line_suffix = format!(":{tail}{line_suffix}");
            clean = head;
        } else {
            break;
        }
    }
    let path = std::path::Path::new(clean);
    let file_name = path.file_name().and_then(|n| n.to_str())?;
    let looks_like_file = file_name.contains('.')
        || matches!(
            file_name.to_ascii_lowercase().as_str(),
            "makefile" | "dockerfile" | "containerfile" | "justfile" | "rakefile" | "gemfile" | "procfile" | "license" | "readme"
        );
    if !looks_like_file {
        return None;
    }
    let (icon, tint) = super::file_kind::file_kind(path);
    let display = match custom_label.map(str::trim).filter(|s| !s.is_empty()) {
        Some(lbl) if !lbl.contains('/') && !lbl.contains('\\') => lbl.to_string(),
        _ => format!("{file_name}{line_suffix}"),
    };
    Some((display, icon, tint))
}

impl Inline {
    fn push(&mut self, s: &str, style: &Style) {
        if s.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(s);
        self.runs.push((s.len(), style.clone()));
        if let Some(url) = &style.link {
            match self.links.last_mut() {
                Some((r, u)) if u == url && r.end == start => r.end = self.text.len(),
                _ => self.links.push((start..self.text.len(), url.clone())),
            }
        }
    }
    /// Push an inline file badge with a leading tinted file-kind icon and clickable basename.
    fn push_file_badge(
        &mut self,
        url: String,
        display: &str,
        icon: SharedString,
        tint: super::file_kind::Tint,
        style: &Style,
    ) {
        let start = self.text.len();
        let badge_style = Style {
            code: false,
            link: Some(url),
            file_badge: true,
            ..style.clone()
        };
        let shown = display.replace(' ', "\u{a0}");
        self.push(&format!("{FILE_LEAD}{shown}"), &badge_style);
        self.file_badges.push((start..self.text.len(), icon, tint));
    }

    /// `s`, with any file paths in it linked to themselves.
    fn push_linking_paths(&mut self, s: &str, style: &Style) {
        if !self.autolink || style.link.is_some() || style.chip {
            return self.push(s, style);
        }
        let mut at = 0;
        for span in path_spans(s) {
            self.push(&s[at..span.start], style);
            let raw = &s[span.clone()];
            if let Some((display, icon, tint)) = file_badge_info(raw, None) {
                self.push_file_badge(raw.to_string(), &display, icon, tint, style);
            } else {
                self.push(raw, &Style { link: Some(raw.to_string()), ..style.clone() });
            }
            at = span.end;
        }
        self.push(&s[at..], style);
    }
    fn walk(&mut self, nodes: &[Node], style: &Style, breaks: Breaks) {
        for n in nodes {
            match n {
                Node::Text(t) => match breaks {
                    Breaks::Soft => self.push_linking_paths(&t.value.replace('\n', " "), style),
                    Breaks::Hard => self.push_linking_paths(&t.value, style),
                },
                Node::Break(_) => self.push("\n", style),
                Node::InlineCode(c) => self.push_linking_paths(
                    &c.value,
                    &Style {
                        code: true,
                        ..style.clone()
                    },
                ),
                Node::Strong(s) => self.walk(
                    &s.children,
                    &Style {
                        bold: true,
                        ..style.clone()
                    },
                    breaks,
                ),
                Node::Emphasis(e) => self.walk(
                    &e.children,
                    &Style {
                        italic: true,
                        ..style.clone()
                    },
                    breaks,
                ),
                Node::Delete(d) => self.walk(
                    &d.children,
                    &Style {
                        strike: true,
                        ..style.clone()
                    },
                    breaks,
                ),
                // A mention from the composer: `[name](<chip:icon|sent>)`.
                Node::Link(l) if l.url.starts_with("chip:") => {
                    let icon = l.url["chip:".len()..].split('|').next().unwrap_or_default().to_string();
                    let mut name = Inline::default();
                    name.walk(&l.children, &Style::default(), Breaks::Soft);
                    let start = self.text.len();
                    let chip = Style { chip: true, ..Style::default() };
                    let shown = name.text.replace(' ', "\u{a0}");
                    self.push(&format!("{}{shown}{}", super::mentions::LEAD, super::mentions::TRAIL), &chip);
                    self.chips.push((start..self.text.len(), icon.into()));
                }
                Node::Link(l) => {
                    let mut label = Inline::default();
                    label.walk(&l.children, &Style::default(), Breaks::Soft);
                    if let Some((display, icon, tint)) = file_badge_info(&l.url, Some(&label.text)) {
                        self.push_file_badge(l.url.clone(), &display, icon, tint, style);
                    } else {
                        self.walk(
                            &l.children,
                            &Style {
                                link: Some(l.url.clone()),
                                ..style.clone()
                            },
                            breaks,
                        );
                    }
                }
                Node::LinkReference(l) => self.walk(&l.children, style, breaks),
                Node::Image(i) if let Some(path) = crate::agent::local_image(&i.url) => self.images.push((i.url.clone(), path)),
                Node::Image(i) => self.push(
                    &format!("[{}]", if i.alt.is_empty() { "image" } else { &i.alt }),
                    &Style {
                        link: Some(i.url.clone()),
                        ..style.clone()
                    },
                ),
                Node::Html(h) => {
                    let lower = h.value.to_ascii_lowercase();
                    if lower.starts_with("<br") {
                        self.push("\n", style);
                    }
                }
                other => {
                    if let Some(children) = other.children() {
                        self.walk(children, style, breaks);
                    }
                }
            }
        }
    }
    fn element(mut self, cx: &Ctx) -> AnyElement {
        let images = std::mem::take(&mut self.images);
        if images.is_empty() {
            return self.text_element(cx);
        }
        let text = (!self.text.trim().is_empty()).then(|| self.text_element(cx));
        col().w_full().gap_2().children(text).children(images.into_iter().map(|(url, path)| image(url, path, cx))).into_any_element()
    }
    fn text_element(mut self, cx: &Ctx) -> AnyElement {
        let colors = cx.colors;
        let runs = self
            .runs
            .iter()
            .map(|(len, s)| TextRun {
                len: *len,
                font: Font {
                    family: if (s.code || s.chip) && !s.file_badge {
                        cx.mono.clone()
                    } else {
                        crate::theme::ui_font()
                    },
                    features: FontFeatures::default(),
                    fallbacks: None,
                    weight: if s.bold {
                        FontWeight::SEMIBOLD
                    } else if s.file_badge {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    },
                    style: if s.italic { FontStyle::Italic } else { FontStyle::Normal },
                },
                color: rgb(if s.link.is_some() {
                    colors.blue
                } else {
                    colors.text
                })
                .into(),
                background_color: ((s.code || s.chip) && !s.file_badge).then(|| rgb(colors.hover).into()),
                underline: (s.link.is_some() && !s.file_badge).then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(Hsla::from(rgb(colors.blue)).opacity(0.4)),
                    wavy: false,
                }),
                strikethrough: s.strike.then(|| StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                }),
            })
            .collect::<Vec<_>>();
        let runs = match &cx.fade {
            Some(fade) => fade_runs(&self.text, runs, fade, &cx.word),
            None => runs,
        };
        let text = SharedString::from(self.text);
        let styled = StyledText::new(text.clone()).with_runs(runs);
        let layout = styled.layout().clone();
        let chips = std::mem::take(&mut self.chips);
        let file_badges: Vec<(Range<usize>, SharedString, Hsla)> = std::mem::take(&mut self.file_badges)
            .into_iter()
            .map(|(range, icon, tint)| (range, icon, rgb(tint.color(colors)).into()))
            .collect();
        let wrap = |child: AnyElement| -> AnyElement {
            if chips.is_empty() && file_badges.is_empty() {
                return child;
            }
            Chips {
                child,
                layout: layout.clone(),
                chips: chips.clone(),
                file_badges: file_badges.clone(),
                border: rgb(colors.border).into(),
                ink: rgb(colors.muted).into(),
            }
            .into_any_element()
        };
        if self.links.is_empty() {
            return cx.selectable(layout.clone(), text, wrap(styled.into_any_element()));
        }
        let (ranges, urls): (Vec<_>, Vec<_>) = self.links.into_iter().unzip();
        let on_link = cx.on_link.clone();
        let linked = InteractiveText::new(cx.id("text"), styled)
            .on_click(ranges, move |ix, window, cx| {
                let Some(url) = urls.get(ix) else { return };
                match &on_link {
                    Some(f) => f(url, window, cx),
                    None if is_web(url) => cx.open_url(url),
                    None => {}
                }
            })
            .into_any_element();
        cx.selectable(layout.clone(), text, wrap(linked))
    }
}

/// `runs` with the still-fading words of `text` drawn at their opacity. Words
/// are counted from `word` on, in rendered order, and `word` moves past them.
/// Runs split only around faded words, so settled text keeps its runs.
fn fade_runs(text: &str, runs: Vec<TextRun>, fade: &super::reveal::Fade, word: &Cell<usize>) -> Vec<TextRun> {
    let mut dim: Vec<(Range<usize>, f32)> = Vec::new();
    let mut n = word.get();
    let mut start = None;
    for (i, c) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
        if !c.is_whitespace() {
            start.get_or_insert(i);
            continue;
        }
        let Some(s) = start.take() else { continue };
        let alpha = fade.opacity(n);
        n += 1;
        if alpha >= 1. {
            continue;
        }
        match dim.last_mut() {
            // Words fading together share one run, spaces included.
            Some((range, a)) if *a == alpha => range.end = i,
            _ => dim.push((s..i, alpha)),
        }
    }
    word.set(n);
    if dim.is_empty() {
        return runs;
    }
    let mut out = Vec::with_capacity(runs.len() + dim.len() * 2);
    let (mut at, mut d) = (0, 0);
    for run in runs {
        let end = at + run.len;
        let mut pos = at;
        while pos < end {
            while d < dim.len() && dim[d].0.end <= pos {
                d += 1;
            }
            let (next, alpha) = match dim.get(d) {
                Some((range, alpha)) if range.start <= pos => (range.end.min(end), *alpha),
                Some((range, _)) => (range.start.min(end), 1.),
                None => (end, 1.),
            };
            let mut piece = run.clone();
            piece.len = next - pos;
            if alpha < 1. {
                piece.color = piece.color.opacity(alpha);
                piece.background_color = piece.background_color.map(|c| c.opacity(alpha));
                if let Some(underline) = &mut piece.underline {
                    underline.color = underline.color.map(|c| c.opacity(alpha));
                }
            }
            out.push(piece);
            pos = next;
        }
        at = end;
    }
    out
}

/// Text with mention chips and inline file-badge icons drawn over it.
struct Chips {
    child: AnyElement,
    layout: TextLayout,
    chips: Vec<(Range<usize>, SharedString)>,
    file_badges: Vec<(Range<usize>, SharedString, Hsla)>,
    border: Hsla,
    ink: Hsla,
}

impl IntoElement for Chips {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for Chips {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }
    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        self.child.prepaint(window, cx);
    }
    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        self.child.paint(window, cx);
        let line = self.layout.line_height();
        for (range, icon) in &self.chips {
            let lead = range.start + super::mentions::LEAD.len();
            let (Some(start), Some(end), Some(name)) = (
                self.layout.position_for_index(range.start),
                self.layout.position_for_index(range.end),
                self.layout.position_for_index(lead),
            ) else {
                continue;
            };
            // A chip split across lines is left as highlighted text.
            if start.y != end.y {
                continue;
            }
            let chip = Bounds::from_corners(point(start.x, start.y + px(1.)), point(end.x, start.y + line - px(1.)));
            window.paint_quad(quad(chip, px(4.), transparent_black(), px(1.), self.border, BorderStyle::Solid));
            let room = name.x - start.x;
            let size = px(12.).min(room - px(4.)).max(px(8.));
            let at = point(start.x + (room - size) / 2., chip.center().y - size / 2.);
            let _ = window.paint_svg(Bounds { origin: at, size: Size { width: size, height: size } }, icon.clone(), TransformationMatrix::unit(), self.ink, cx);
        }
        for (range, icon, color) in &self.file_badges {
            let lead = range.start + FILE_LEAD.len();
            let (Some(start), Some(name)) = (
                self.layout.position_for_index(range.start),
                self.layout.position_for_index(lead),
            ) else {
                continue;
            };
            if start.y != name.y {
                continue;
            }
            let room = (name.x - start.x).max(px(0.));
            let size = px(13.).min(room - px(2.)).max(px(9.));
            let at = point(start.x + ((room - size) / 2.).max(px(0.)), start.y + (line - size) / 2.);
            let _ = window.paint_svg(
                Bounds {
                    origin: at,
                    size: Size {
                        width: size,
                        height: size,
                    },
                },
                icon.clone(),
                TransformationMatrix::unit(),
                *color,
                cx,
            );
        }
    }
}

/// An image in the transcript, at most a comfortable size; clicking it opens
/// it in a tab, as its link would.
fn image(url: String, path: std::path::PathBuf, cx: &Ctx) -> AnyElement {
    let on_link = cx.on_link.clone();
    div()
        .id(cx.id("image"))
        .flex_shrink_0()
        .max_w_full()
        .rounded(px(6.))
        .overflow_hidden()
        .border_1()
        .border_color(rgb(cx.colors.border))
        .cursor_pointer()
        .on_click(move |_, window, cx| {
            if let Some(f) = &on_link {
                f(&url, window, cx);
            }
        })
        .child(img(path).max_w(px(560.)).max_h(px(420.)).object_fit(ObjectFit::Contain))
        .into_any_element()
}

fn inline(nodes: &[Node], cx: &Ctx) -> AnyElement {
    inline_styled(nodes, &Style::default(), cx)
}

fn inline_styled(nodes: &[Node], style: &Style, cx: &Ctx) -> AnyElement {
    let mut i = Inline { autolink: cx.on_link.is_some(), ..Inline::default() };
    i.walk(nodes, style, cx.breaks);
    i.element(cx)
}

/// How wide each column of a table should be, as fractions of the whole: by
/// its longest cell, within limits so short columns stay readable and long
/// ones wrap instead of crowding the rest out.
fn column_widths(t: &markdown::mdast::Table) -> Vec<f32> {
    let mut longest: Vec<usize> = Vec::new();
    for tr in &t.children {
        let Node::TableRow(tr) = tr else { continue };
        for (c, cell) in tr.children.iter().enumerate() {
            let mut i = Inline::default();
            i.walk(cell.children().map(Vec::as_slice).unwrap_or_default(), &Style::default(), Breaks::Soft);
            let len = i.text.chars().count();
            if c >= longest.len() {
                longest.resize(c + 1, 0);
            }
            longest[c] = longest[c].max(len);
        }
    }
    let weights: Vec<f32> = longest.iter().map(|&n| n.clamp(6, 40) as f32).collect();
    let total: f32 = weights.iter().sum();
    weights.iter().map(|w| w / total.max(1.)).collect()
}

/// Text inside HTML blocks (e.g. `<details>`), without the tags.
fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How long a code block's copy button says "Copied" after a click.
const COPIED_FOR: std::time::Duration = std::time::Duration::from_millis(1500);

thread_local! {
    /// The copy button clicked last and when. Rendering here is stateless, so the
    /// button finds its feedback by its element id, which is stable across frames.
    static COPIED: std::cell::RefCell<Option<(ElementId, std::time::Instant)>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn recently_copied(id: &ElementId) -> bool {
    COPIED.with_borrow(|c| matches!(c, Some((at, when)) if at == id && when.elapsed() < COPIED_FOR))
}

/// Show the check on `id`'s button, then redraw once it should go back to "Copy".
pub(super) fn mark_copied(id: ElementId, cx: &mut App) {
    COPIED.set(Some((id, std::time::Instant::now())));
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(COPIED_FOR).await;
        let _ = cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

fn blocks(nodes: &[Node], cx: &Ctx) -> Vec<AnyElement> {
    nodes.iter().filter_map(|n| block(n, cx)).collect()
}

fn block(node: &Node, cx: &Ctx) -> Option<AnyElement> {
    let colors = cx.colors;
    Some(match node {
        Node::Paragraph(p) => div().w_full().line_height(relative(1.55)).child(inline(&p.children, cx)).into_any_element(),
        Node::Heading(h) => {
            let size = crate::theme::scaled_ui(match h.depth {
                1 => 19.,
                2 => 16.5,
                3 => 14.5,
                _ => 13.5,
            });
            div()
                .w_full()
                .pt(px(if h.depth <= 2 { 6. } else { 2. }))
                .text_size(px(size))
                .line_height(relative(if h.depth <= 2 { 1.25 } else { 1.35 }))
                .font_weight(FontWeight::SEMIBOLD)
                .when(h.depth <= 2, |d| d.pb(px(6.)).border_b_1().border_color(rgb(colors.row_border)))
                .child(inline(&h.children, cx))
                .into_any_element()
        }
        Node::List(l) => {
            let start = l.start.unwrap_or(1);
            let mut list = col().w_full().gap(px(if l.spread { 8. } else { 3. }));
            for (i, item) in l.children.iter().enumerate() {
                let Node::ListItem(item) = item else { continue };
                let marker = match item.checked {
                    Some(done) => div()
                        .mt(px(3.))
                        .size(px(13.))
                        .rounded(px(3.))
                        .border_1()
                        .border_color(rgb(if done { colors.green } else { colors.border }))
                        .when(done, |d| d.bg(rgb(colors.green)))
                        .into_any_element(),
                    None if l.ordered => div()
                        .text_color(rgb(colors.muted))
                        .child(format!("{}.", start as usize + i))
                        .into_any_element(),
                    None => div().text_color(rgb(colors.muted)).child("•").into_any_element(),
                };
                list = list.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(div().w(px(18.)).flex_shrink_0().flex().justify_end().line_height(relative(1.55)).child(marker))
                        .child(col().flex_1().min_w_0().gap(px(6.)).children(blocks(&item.children, cx))),
                );
            }
            list.into_any_element()
        }
        Node::Code(c) => {
            let code = c.value.clone();
            let copy_id = cx.id("copy");
            let copied = recently_copied(&copy_id);
            // Fenced blocks that name a language get its colours.
            let styles = c.lang.as_deref().and_then(|lang| super::syntax::cached(lang, &c.value));
            let lines = super::syntax::lines(&c.value);
            div()
                .w_full()
                .rounded(px(10.))
                .border_1()
                .border_color(rgb(colors.row_border))
                .bg(rgb(colors.panel))
                .overflow_hidden()
                .child(
                    row()
                        .h(px(28.))
                        .px_3()
                        .border_b_1()
                        .border_color(rgb(colors.row_border))
                        .font_family(cx.mono.clone())
                        .text_size(px(crate::theme::scaled_mono(11.)))
                        .text_color(rgb(colors.quiet))
                        .child(c.lang.as_deref().unwrap_or("text").to_string())
                        .child(div().flex_1())
                        .child(
                            row()
                                .id(copy_id.clone())
                                .h(px(22.))
                                .gap(px(4.))
                                .px(px(6.))
                                .rounded(px(5.))
                                .text_color(rgb(if copied { colors.green } else { colors.muted }))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                .when(copied, |d| {
                                    d.child(
                                        super::ui::icon(gpui_component::IconName::Check)
                                            .size(px(11.))
                                            .text_color(rgb(colors.green)),
                                    )
                                })
                                .child(if copied { "Copied" } else { "Copy" })
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                                    mark_copied(copy_id.clone(), cx);
                                }),
                        ),
                )
                .child(
                    div()
                        .id(cx.id("code"))
                        .w_full()
                        .overflow_x_scroll()
                        // A sideways swipe scrolls the code; the page keeps vertical ones.
                        .map(|mut d| {
                            d.style().restrict_scroll_to_axis = Some(true);
                            d
                        })
                        .flex()
                        .font_family(cx.mono.clone())
                        .text_size(cx.mono_size)
                        .line_height(relative(1.5))
                        .text_color(rgb(colors.code))
                        // Lines keep their full width, so long ones scroll rather than clip.
                        .child(col().flex_shrink_0().p(px(10.)).children(lines.into_iter().enumerate().map(|(n, line)| {
                            let marks = styles.as_ref().and_then(|s| s.line(colors.dark, n)).cloned().unwrap_or_default();
                            let styled = StyledText::new(line.clone()).with_highlights(marks);
                            let layout = styled.layout().clone();
                            div().whitespace_nowrap().min_h(px(4.)).child(cx.selectable(layout, line, styled.into_any_element()))
                        }))),
                )
                .into_any_element()
        }
        Node::Blockquote(b) => col()
            .w_full()
            .gap(px(8.))
            .pl_3()
            .border_l_2()
            .border_color(rgb(colors.border))
            .text_color(rgb(colors.muted))
            .children(blocks(&b.children, cx))
            .into_any_element(),
        Node::ThematicBreak(_) => div().w_full().h(px(1.)).bg(rgb(colors.border)).into_any_element(),
        Node::Table(t) => {
            let widths = column_widths(t);
            let mut table = col()
                .w_full()
                .rounded(px(10.))
                .border_1()
                .border_color(rgb(colors.border))
                .overflow_hidden();
            for (r, tr) in t.children.iter().enumerate() {
                let Node::TableRow(tr) = tr else { continue };
                let header = r == 0;
                let style = Style { bold: header, ..Style::default() };
                let mut line = row()
                    .w_full()
                    .map(|mut d| {
                        // Every cell as tall as the row, so the column rules run its full height.
                        d.style().align_items = Some(AlignItems::Stretch);
                        d
                    })
                    .when(!header, |d| d.border_t_1().border_color(rgb(colors.row_border)))
                    .when(header, |d| d.bg(rgb(colors.chrome)));
                for (c, cell) in tr.children.iter().enumerate() {
                    let Node::TableCell(cell) = cell else { continue };
                    let align = t.align.get(c).copied().unwrap_or(AlignKind::None);
                    line = line.child(
                        // A block, not a flex row, so the text wraps to the cell's width.
                        div()
                            .w(relative(widths.get(c).copied().unwrap_or(0.)))
                            .flex_shrink_0()
                            .min_w_0()
                            .px_2()
                            .py(px(5.))
                            .when(c > 0, |d| d.border_l_1().border_color(rgb(colors.row_border)))
                            .map(|d| match align {
                                AlignKind::Center => d.text_center(),
                                AlignKind::Right => d.text_right(),
                                _ => d,
                            })
                            .child(inline_styled(&cell.children, &style, cx)),
                    );
                }
                table = table.child(line);
            }
            table.into_any_element()
        }
        Node::Html(h) => {
            let text = strip_tags(&h.value);
            if text.is_empty() {
                return None;
            }
            div().w_full().text_color(rgb(colors.muted)).child(text).into_any_element()
        }
        Node::Root(r) => col().w_full().gap(px(10.)).children(blocks(&r.children, cx)).into_any_element(),
        Node::Definition(_) | Node::FootnoteDefinition(_) | Node::Yaml(_) | Node::Toml(_) => return None,
        other => {
            let children = other.children()?;
            div().w_full().child(inline(children, cx)).into_any_element()
        }
    })
}

/// Render Markdown text. Unparsable input falls back to plain text.
#[allow(clippy::too_many_arguments)]
pub fn render(
    id: SharedString,
    text: &str,
    breaks: Breaks,
    colors: Palette,
    mono: SharedString,
    mono_size: Pixels,
    select: Option<(super::select::Shared, usize)>,
    on_link: Option<OnLink>,
) -> AnyElement {
    render_with(id, text, breaks, colors, mono, mono_size, select, on_link, None).0
}

/// Render the revealed part of a streaming reply, fading its words in by
/// `fade`. Also returns how many words were drawn, for the next frame.
#[allow(clippy::too_many_arguments)]
pub fn render_revealing(
    id: SharedString,
    text: &str,
    breaks: Breaks,
    colors: Palette,
    mono: SharedString,
    mono_size: Pixels,
    select: Option<(super::select::Shared, usize)>,
    on_link: Option<OnLink>,
    fade: super::reveal::Fade,
) -> (AnyElement, usize) {
    render_with(id, text, breaks, colors, mono, mono_size, select, on_link, Some(fade))
}

#[allow(clippy::too_many_arguments)]
fn render_with(
    id: SharedString,
    text: &str,
    breaks: Breaks,
    colors: Palette,
    mono: SharedString,
    mono_size: Pixels,
    select: Option<(super::select::Shared, usize)>,
    on_link: Option<OnLink>,
    fade: Option<super::reveal::Fade>,
) -> (AnyElement, usize) {
    super::syntax::set_dark(colors.dark);
    let cx = Ctx {
        id,
        next: Cell::new(0),
        colors,
        mono,
        mono_size,
        breaks,
        select,
        segment: Cell::new(0),
        on_link,
        fade,
        word: Cell::new(0),
    };
    let element = render_ast(&cx, text);
    (element, cx.word.get())
}

fn render_ast(cx: &Ctx, text: &str) -> AnyElement {
    match parsed_markdown(&cx.id, text) {
        Ok(ast) => match ast.as_ref() {
            Node::Root(root) => col()
                .w_full()
                .gap(px(10.))
                .text_size(px(crate::theme::ui_size()))
                .children(blocks(&root.children, cx))
                .into_any_element(),
            _ => div()
                .text_size(px(crate::theme::ui_size()))
                .child(text.to_string())
                .into_any_element(),
        },
        Err(()) => div()
            .text_size(px(crate::theme::ui_size()))
            .child(text.to_string())
            .into_any_element(),
    }
}

/// The text segments `render` registers as selectable, without creating any
/// layouts. Virtual transcript rows use this to keep find and copy complete
/// before a row has ever been mounted.
pub fn logical_segments(text: &str, breaks: Breaks) -> Vec<SharedString> {
    let Ok(ast) = parsed_markdown_by_text(text) else {
        return vec![text.to_string().into()];
    };

    let mut segments = Vec::new();
    match ast.as_ref() {
        Node::Root(root) => collect_block_segments(&root.children, breaks, &mut segments),
        node => collect_one_block_segment(node, breaks, &mut segments),
    }
    segments
}

fn collect_inline_segment(
    nodes: &[Node],
    style: &Style,
    breaks: Breaks,
    segments: &mut Vec<SharedString>,
) {
    let mut inline = Inline::default();
    inline.walk(nodes, style, breaks);

    // `Inline::element` omits its text child when an image is the sole inline
    // content, so do the same rather than creating a key the renderer lacks.
    if inline.images.is_empty() || !inline.text.trim().is_empty() {
        segments.push(inline.text.into());
    }
}

fn collect_block_segments(nodes: &[Node], breaks: Breaks, segments: &mut Vec<SharedString>) {
    for node in nodes {
        collect_one_block_segment(node, breaks, segments);
    }
}

fn collect_one_block_segment(node: &Node, breaks: Breaks, segments: &mut Vec<SharedString>) {
    match node {
        Node::Paragraph(paragraph) => {
            collect_inline_segment(&paragraph.children, &Style::default(), breaks, segments)
        }
        Node::Heading(heading) => {
            collect_inline_segment(&heading.children, &Style::default(), breaks, segments)
        }
        Node::List(list) => {
            for item in &list.children {
                if let Node::ListItem(item) = item {
                    collect_block_segments(&item.children, breaks, segments);
                }
            }
        }
        Node::Code(code) => segments.extend(super::syntax::lines(&code.value)),
        Node::Blockquote(quote) => collect_block_segments(&quote.children, breaks, segments),
        Node::Table(table) => {
            for (row_index, row) in table.children.iter().enumerate() {
                let Node::TableRow(row) = row else { continue };
                let style = Style {
                    bold: row_index == 0,
                    ..Style::default()
                };
                for cell in &row.children {
                    if let Node::TableCell(cell) = cell {
                        collect_inline_segment(&cell.children, &style, breaks, segments);
                    }
                }
            }
        }
        Node::Html(_)
        | Node::ThematicBreak(_)
        | Node::Definition(_)
        | Node::FootnoteDefinition(_)
        | Node::Yaml(_)
        | Node::Toml(_) => {}
        Node::Root(root) => collect_block_segments(&root.children, breaks, segments),
        other => {
            if let Some(children) = other.children() {
                collect_inline_segment(children, &Style::default(), breaks, segments);
            }
        }
    }
}

/// The Markdown targets and plain-text paths a transcript message refers to.
pub(super) fn mentioned_paths(text: &str) -> Vec<String> {
    fn visit(node: &Node, paths: &mut Vec<String>) {
        let value = match node {
            Node::Text(text) => Some(&text.value),
            Node::InlineCode(code) => Some(&code.value),
            Node::Image(image) => {
                paths.push(image.url.clone());
                None
            }
            Node::Link(link) if link.url.starts_with("chip:") => {
                if let Some((_, sent)) = link.url.split_once('|') {
                    paths.push(sent.trim_start_matches('@').to_string());
                }
                return;
            }
            Node::Link(link) => {
                paths.push(link.url.clone());
                None
            }
            _ => None,
        };

        if let Some(value) = value {
            paths.extend(
                path_spans(value)
                    .into_iter()
                    .map(|span| value[span].to_string()),
            );
        }
        if let Some(children) = node.children() {
            for child in children {
                visit(child, paths);
            }
        }
    }

    let Ok(root) = parse_markdown(text) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    visit(&root, &mut paths);

    let mut seen = std::collections::HashSet::new();
    paths.retain(|path| seen.insert(path.clone()));
    paths
}

/// Where `s` names files or folders in plain text: `src/x.rs`, `src/x.rs:12`,
/// `./out/a.webm`, `/Users/me/notes`, `~/Downloads/a.png`. Relative paths need
/// a folder and an extension, so prose like "and/or" stays text.
fn path_spans(s: &str) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    let mut start = None;
    for (i, ch) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
        match (ch.is_whitespace(), start) {
            (false, None) => start = Some(i),
            (true, Some(from)) => {
                start = None;
                let word = &s[from..i];
                let lead = word.len() - word.trim_start_matches(['(', '[', '<', '"', '\'', '`']).len();
                let word = word[lead..].trim_end_matches([')', ']', '>', '"', '\'', '`', '.', ',', ';', ':', '!', '?']);
                if is_path(word) {
                    spans.push(from + lead..from + lead + word.len());
                }
            }
            _ => {}
        }
    }
    spans
}

fn is_path(word: &str) -> bool {
    if word.contains("://") || !word.contains('/') {
        return false;
    }
    // A trailing `:12`, `:12:3` or `:12-20`.
    let mut path = word;
    for _ in 0..2 {
        match path.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit() || b == b'-') => path = head,
            _ => break,
        }
    }
    if !path.chars().all(|c| c.is_alphanumeric() || "/._-~@+".contains(c)) || path.contains("//") {
        return false;
    }
    let parts = path.split('/').filter(|p| !p.is_empty()).count();
    if path.starts_with('/') || path.starts_with("~/") {
        return parts >= 2;
    }
    let first = path.chars().next().unwrap_or(' ');
    let named = path.rsplit('/').next().and_then(|name| name.rsplit_once('.')).is_some_and(|(stem, ext)| {
        !stem.is_empty() && (1..=10).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()) && ext.chars().any(|c| c.is_ascii_alphabetic())
    });
    parts >= 2 && (first.is_alphanumeric() || first == '.' || first == '_') && (named || path.starts_with("./") || path.starts_with("../"))
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's own `test` attribute would shadow the built-in one.
    use super::{
        Breaks, Inline, Node, PARSE_CACHE_BUCKETS, PARSE_CACHE_ENTRIES_PER_BUCKET, Style,
        clear_parse_cache, logical_segments, mentioned_paths, parse_count, parsed_markdown,
        path_spans, strip_tags,
    };

    fn run(len: usize) -> gpui::TextRun {
        gpui::TextRun {
            len,
            font: gpui::font("Helvetica"),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }
    }

    #[test]
    fn fades_only_the_trailing_words_and_counts_every_word() {
        use super::super::reveal::Fade;
        let text = "one two three four";
        // Words 0..2 settled, 2 halfway, 3 not yet reported.
        let fade = Fade::new(3, vec![(2..3, 0.5)]);
        let word = std::cell::Cell::new(0);
        let runs = super::fade_runs(text, vec![run(4), run(14)], &fade, &word);
        assert_eq!(word.get(), 4);
        let shape: Vec<(usize, f32)> = runs.iter().map(|r| (r.len, r.color.a)).collect();
        assert_eq!(shape, [(4, 1.), (4, 1.), (5, 0.5), (1, 1.), (4, 0.)]);
        assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), text.len());
        // Settled text keeps its runs untouched; the count carries across blocks.
        let runs = super::fade_runs("five six", vec![run(8)], &Fade::new(9, vec![]), &word);
        assert_eq!(runs.len(), 1);
        assert_eq!(word.get(), 6);
    }

    #[test]
    fn finds_media_references_in_markdown_and_chips() {
        let text = "Recorded `out/demo.mp4` and ![shot](/tmp/a.png).\n\nSee [the clip](./clips/b.webm), and [x](<chip:file|@shots/c.png>). Twice: out/demo.mp4";
        assert_eq!(
            mentioned_paths(text),
            [
                "out/demo.mp4",
                "/tmp/a.png",
                "./clips/b.webm",
                "shots/c.png"
            ]
        );
    }
    use gpui::SharedString;
    use std::rc::Rc;

    #[test]
    fn reuses_only_the_current_source_for_a_render_id() {
        clear_parse_cache();
        let id: SharedString = "markdown-cache-test".into();
        let first = parsed_markdown(&id, "one").unwrap();
        let again = parsed_markdown(&id, "one").unwrap();
        let changed = parsed_markdown(&id, "two").unwrap();

        assert!(
            Rc::ptr_eq(&first, &again),
            "unchanged Markdown reuses its parsed tree"
        );
        assert!(
            !Rc::ptr_eq(&first, &changed),
            "same-length edits replace stale Markdown"
        );
    }

    #[test]
    fn cache_admits_a_new_thread_after_reaching_capacity() {
        clear_parse_cache();
        for n in 0..PARSE_CACHE_BUCKETS * PARSE_CACHE_ENTRIES_PER_BUCKET {
            let id: SharedString = format!("markdown-cache-overflow-{n}").into();
            parsed_markdown(&id, "reply").unwrap();
        }
        let new_thread: SharedString = "markdown-cache-new-thread".into();
        let first = parsed_markdown(&new_thread, "fresh reply").unwrap();
        let again = parsed_markdown(&new_thread, "fresh reply").unwrap();

        assert!(
            Rc::ptr_eq(&first, &again),
            "a new thread stays cacheable after earlier transcripts fill other buckets"
        );
    }

    #[test]
    fn cache_keeps_one_medium_sized_reply_warm() {
        clear_parse_cache();
        let id: SharedString = "markdown-cache-medium-reply".into();
        let reply = format!("{}\n", "word ".repeat(4_800));
        assert!(reply.len() > 16 * 1024 && reply.len() < 64 * 1024);

        let first = parsed_markdown(&id, &reply).unwrap();
        let again = parsed_markdown(&id, &reply).unwrap();

        assert!(
            Rc::ptr_eq(&first, &again),
            "a cacheable medium reply remains warm in its bucket"
        );
    }

    fn flatten(src: &str, breaks: Breaks) -> Inline {
        let Ok(Node::Root(root)) = markdown::to_mdast(src, &markdown::ParseOptions::gfm()) else {
            panic!()
        };
        let Node::Paragraph(p) = &root.children[0] else { panic!() };
        let mut i = Inline::default();
        i.walk(&p.children, &Style::default(), breaks);
        i
    }
    #[test]
    fn local_images_leave_the_text() {
        let i = flatten("See ![chart](/tmp/chart.png) and ![remote](https://x.dev/a.png) and ![v](/tmp/a.mp4)", Breaks::Soft);
        assert_eq!(i.images, [("/tmp/chart.png".to_string(), std::path::PathBuf::from("/tmp/chart.png"))]);
        assert_eq!(i.text, "See  and [remote] and [v]");
    }

    #[test]
    fn styles_inline_code_and_links() {
        let i = flatten("Run `cargo test` or see [the docs](https://x.dev) now", Breaks::Soft);
        assert_eq!(i.text, "Run cargo test or see the docs now");
        assert!(i.runs.iter().any(|(len, s)| s.code && *len == "cargo test".len()));
        assert_eq!(i.links, vec![(22..30, "https://x.dev".to_string())]);
    }
    #[test]
    fn chip_links_become_chips() {
        let i = flatten("see [my file.rs](<chip:app-icons/file-code.svg|@src/my file.rs>) now", Breaks::Hard);
        assert_eq!(i.chips.len(), 1);
        assert_eq!(i.chips[0].1.as_ref(), "app-icons/file-code.svg");
        assert!(i.text[i.chips[0].0.clone()].contains("my\u{a0}file.rs"));
        assert!(i.links.is_empty() && i.text.starts_with("see ") && i.text.ends_with(" now"));
    }
    #[test]
    fn finds_paths_in_text() {
        let found = |s: &str| path_spans(s).into_iter().map(|r| s[r].to_string()).collect::<Vec<_>>();
        assert_eq!(found("Video: output/review-recordings/eng-1165/scan-to-admit.webm (about 35s)."), ["output/review-recordings/eng-1165/scan-to-admit.webm"]);
        assert_eq!(found("see (src/x.rs:12), ~/Downloads/a.png and /Users/me/notes."), ["src/x.rs:12", "~/Downloads/a.png", "/Users/me/notes"]);
        assert_eq!(found("and/or, km/h, 1.2/3.4, https://x.dev/a.rs, Cargo.toml, /"), Vec::<String>::new());
    }

    #[test]
    fn logical_segments_follow_rendered_selectable_order() {
        let segments = logical_segments(
            "heading\n=======\n\nA **paragraph**.\n\n```rs\nlet x = 1;\nlet y = 2;\n```\n\n| left | right |\n| --- | --- |\n| one | two |",
            Breaks::Hard,
        );

        assert_eq!(
            segments
                .iter()
                .map(AsRef::<str>::as_ref)
                .collect::<Vec<_>>(),
            [
                "heading",
                "A paragraph.",
                "let x = 1;",
                "let y = 2;",
                "left",
                "right",
                "one",
                "two"
            ],
        );
    }
    #[test]
    fn links_paths_only_when_asked() {
        let Ok(Node::Root(root)) = markdown::to_mdast("open `src/a.rs` or src/b.rs now", &markdown::ParseOptions::gfm()) else { panic!() };
        let Node::Paragraph(p) = &root.children[0] else { panic!() };
        let mut i = Inline { autolink: true, ..Inline::default() };
        i.walk(&p.children, &Style::default(), Breaks::Soft);
        assert_eq!(i.links.iter().map(|(_, u)| u.as_str()).collect::<Vec<_>>(), ["src/a.rs", "src/b.rs"]);
        assert_eq!(i.file_badges.len(), 2);
        assert!(i.text.contains("a.rs") && i.text.contains("b.rs"));
        assert!(!i.text.contains("src/a.rs"));
        assert!(flatten("open src/b.rs now", Breaks::Soft).links.is_empty());
    }

    #[test]
    fn markdown_file_links_become_file_badges() {
        let i = flatten(
            "Edited [agent.rs](file:///repo/src/agent.rs) and [src/settings.rs](src/settings.rs) plus [docs](https://example.com).",
            Breaks::Soft,
        );
        assert_eq!(i.file_badges.len(), 2);
        assert_eq!(i.links.len(), 3);
        assert!(i.text[i.file_badges[0].0.clone()].ends_with("agent.rs"));
        assert!(i.text[i.file_badges[1].0.clone()].ends_with("settings.rs"));
        assert_eq!(i.file_badges[0].2, super::super::file_kind::Tint::Orange);
    }
    #[test]
    fn soft_and_hard_breaks() {
        assert_eq!(flatten("one\ntwo", Breaks::Soft).text, "one two");
        assert_eq!(flatten("one\ntwo", Breaks::Hard).text, "one\ntwo");
    }
    #[test]
    fn logical_segments_and_render_share_parse_cache() {
        clear_parse_cache();
        let id: SharedString = "streaming-row-1".into();
        let text = "Streaming **markdown** block\n\n```rs\nlet x = 1;\n```";

        let segments = logical_segments(text, Breaks::Hard);
        assert_eq!(parse_count(), 1);
        assert_eq!(
            segments.iter().map(AsRef::<str>::as_ref).collect::<Vec<_>>(),
            ["Streaming markdown block", "let x = 1;"]
        );

        let _ast = parsed_markdown(&id, text).unwrap();
        assert_eq!(
            parse_count(),
            1,
            "parsed_markdown should reuse the AST parsed by logical_segments"
        );
    }

    #[test]
    fn strips_html_tags() {
        assert_eq!(strip_tags("<details><summary>More</summary> info</details>"), "More info");
    }
}
