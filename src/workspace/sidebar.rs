//! The unified sidebar: project folders, thread list, filter pills, activity
//! summary, and collapsed icon rail.
use super::chrome::{agent_glyph, open_with_item, reveal_item};
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui_component::{Icon, IconName, Sizable, input::Input, tooltip::Tooltip};
use std::time::Duration;

#[derive(Clone)]
struct ActivityEntry {
    proj_idx: usize,
    thread_idx: usize,
    project_name: SharedString,
    thread_title: SharedString,
    agent_glyph: Icon,
    project_hue: u32,
    state: ThreadState,
    elapsed_ms: i64,
}

fn format_elapsed(ms: i64) -> String {
    let secs = (ms.max(0)) / 1000;
    if secs < 60 {
        format!("0:{secs:02}")
    } else if secs < 3600 {
        format!("{}:{:02}", secs / 60, secs % 60)
    } else {
        format!("{}h{:02}m", secs / 3600, (secs / 60) % 60)
    }
}

/// Threads with nothing new for this long fade back in the list: three days.
const STALE_THREAD_MS: i64 = 3 * 24 * 60 * 60 * 1000;

/// Token threshold at or above which a thread is considered heavy and gets a badge.
const HEAVY_THREAD_TOKENS: u64 = 150_000;
/// Context-window usage percentage at or above which a thread is considered heavy.
const HEAVY_THREAD_PERCENT: u64 = 65;

/// Unified sidebar thread hygiene filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SidebarThreadFilter {
    #[default]
    All,
    Live,
    Unread,
    Pinned,
    Heavy,
}

impl SidebarThreadFilter {
    const ALL: [Self; 5] = [Self::All, Self::Live, Self::Unread, Self::Pinned, Self::Heavy];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Live => "Live",
            Self::Unread => "Unread",
            Self::Pinned => "Pinned",
            Self::Heavy => "Heavy",
        }
    }

    fn glyph(self) -> Glyph {
        match self {
            Self::All => Glyph::Rows,
            Self::Live => Glyph::CircleDot,
            Self::Unread => Glyph::Mail,
            Self::Pinned => Glyph::Pin,
            Self::Heavy => Glyph::Gauge,
        }
    }

    pub(super) fn matches(self, t: &Thread) -> bool {
        match self {
            Self::All => true,
            Self::Live => t.state.busy(),
            Self::Unread => t.unread,
            Self::Pinned => t.pinned_at.is_some(),
            Self::Heavy => is_heavy_thread(t),
        }
    }
}

/// Returns true when a thread's latest audit meets the heavy-context threshold.
pub(super) fn is_heavy_thread(t: &Thread) -> bool {
    t.latest_audit.as_ref().is_some_and(|audit| {
        audit.used_tokens >= HEAVY_THREAD_TOKENS
            || (audit.window_size > 0
                && audit.used_tokens.saturating_mul(100)
                    >= audit.window_size.saturating_mul(HEAVY_THREAD_PERCENT))
    })
}

/// Formats a compact token badge (e.g. `240k`) when `used_tokens >= 150_000`.
pub(super) fn format_token_badge(used_tokens: u64) -> Option<String> {
    if used_tokens < HEAVY_THREAD_TOKENS {
        return None;
    }
    if used_tokens >= 1_000_000 {
        Some(format!("{:.1}M", used_tokens as f64 / 1_000_000.0))
    } else {
        Some(format!("{}k", (used_tokens + 500) / 1_000))
    }
}

/// A compact relative age for the thread list, with stable boundaries so rows
/// don't shift between wordy date formats as they age.
pub(super) fn short_age(at_ms: i64, now_ms: i64) -> String {
    let age = now_ms.saturating_sub(at_ms).max(0);
    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    const WEEK: i64 = 7 * DAY;

    match age {
        0..MINUTE => "now".into(),
        MINUTE..HOUR => format!("{}m", age / MINUTE),
        HOUR..DAY => format!("{}h", age / HOUR),
        DAY..WEEK => format!("{}d", age / DAY),
        _ => format!("{}w", age / WEEK),
    }
}

/// The thread list's sections, by the day a thread's sort time falls on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Day {
    Today,
    Yesterday,
    Older,
}
impl Day {
    fn title(self) -> &'static str {
        match self {
            Day::Today => "Today",
            Day::Yesterday => "Yesterday",
            Day::Older => "Older",
        }
    }
}

/// Number of threads shown inside an expanded sidebar project before `Show more`
/// folds the rest: the latest/active thread plus up to 4 more.
pub(super) const INITIAL_PROJECT_THREADS: usize = 5;

/// Partition a project's ordered thread indices into the initial visible slice
/// (up to 5 threads, keeping an older active thread visible in the last slot)
/// and the overflow slice revealed by `Show more`.
pub(super) fn partition_project_threads(
    ordered: &[usize],
    active_thread: Option<usize>,
    searching: bool,
) -> (Vec<usize>, Vec<usize>) {
    if searching || ordered.len() <= INITIAL_PROJECT_THREADS {
        return (ordered.to_vec(), Vec::new());
    }
    let mut initial = ordered[..INITIAL_PROJECT_THREADS].to_vec();
    let mut overflow = ordered[INITIAL_PROJECT_THREADS..].to_vec();
    if let Some(active) = active_thread
        && let Some(pos) = overflow.iter().position(|&ti| ti == active)
    {
        let displaced = initial[INITIAL_PROJECT_THREADS - 1];
        initial[INITIAL_PROJECT_THREADS - 1] = active;
        overflow.remove(pos);
        overflow.insert(0, displaced);
    }
    (initial, overflow)
}

/// The order the list shows `threads` in, newest first by `sort`, each with
/// its section. A thread with nothing in it yet is new: it leads. One with no
/// times to go on goes last, among the older ones. Ties keep the stored order.
pub(super) fn thread_order(threads: &[Thread], sort: ThreadSort, now: chrono::DateTime<chrono::Local>) -> Vec<(Day, usize)> {
    use chrono::TimeZone;
    let key = |t: &Thread| {
        if t.is_blank() {
            return Some(now.timestamp_millis());
        }
        match sort {
            ThreadSort::LastActive => t.last_active(),
            ThreadSort::Created => t.started(),
        }
    };
    let today = now.date_naive();
    let day = |at: Option<i64>| {
        let Some(date) = at.and_then(|ms| chrono::Local.timestamp_millis_opt(ms).single()).map(|d| d.date_naive()) else {
            return Day::Older;
        };
        if date >= today {
            Day::Today
        } else if Some(date) == today.pred_opt() {
            Day::Yesterday
        } else {
            Day::Older
        }
    };
    let mut order: Vec<(Option<i64>, usize)> = threads.iter().enumerate().map(|(i, t)| (key(t), i)).collect();
    // `None` sorts below every time.
    order.sort_by(|a, b| b.0.cmp(&a.0));
    order.into_iter().map(|(at, i)| (day(at), i)).collect()
}

fn state_mark(colors: Palette, state: ThreadState, unread: bool) -> AnyElement {
    match state {
        ThreadState::Running => spinner(colors).into_any_element(),
        ThreadState::Waiting => icon(Glyph::CircleDot).size(px(13.)).text_color(rgb(colors.blue)).into_any_element(),
        ThreadState::Done => div()
            .size(px(13.))
            .flex()
            .items_center()
            .justify_center()
            .child(div().size(px(6.)).rounded_full().bg(rgb(if unread { colors.blue } else { colors.quiet })))
            .into_any_element(),
        ThreadState::Idle => icon(Glyph::CircleDashed).size(px(13.)).text_color(rgb(colors.quiet)).into_any_element(),
        ThreadState::Failed => icon(IconName::TriangleAlert)
            .size(px(13.))
            .text_color(rgb(if unread { colors.red } else { colors.quiet }))
            .into_any_element(),
    }
}

/// The widest a tab's label grows before it ends in an ellipsis.
const STALE_MS: i64 = 24 * 60 * 60 * 1000;

/// A project's colour, from its parent folder and name, so it stays put when
/// projects move. FNV-1a, so it doesn't change between Rust releases. Any hue
/// on the wheel, with a little play in saturation and lightness, kept bright
/// enough to read on the theme.
fn project_hue(colors: Palette, path: &Path) -> u32 {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let key = format!("{}/{}", path.parent().map(name).unwrap_or_default(), name(path));
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let h = (hash % 360) as f32 / 360.;
    let s = 0.55 + ((hash >> 16) % 30) as f32 / 100.;
    let l = if colors.dark { 0.62 } else { 0.40 } + ((hash >> 32) % 10) as f32 / 100.;
    let c = Rgba::from(hsla(h, s, l, 1.));
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    byte(c.r) << 16 | byte(c.g) << 8 | byte(c.b)
}

/// A Kubilay-style pastel/tinted folder (or chat) badge in the project's hue.
fn folder_badge(is_folder: bool, open: bool, hue: u32, box_size: f32, icon_size: f32, active: bool) -> Div {
    let radius = if box_size >= 32. { 9. } else { 6. };
    let glyph: Icon = if is_folder {
        if open { IconName::FolderOpen.into() } else { IconName::Folder.into() }
    } else {
        Glyph::Message.into()
    };
    div()
        .size(px(box_size))
        .flex_shrink_0()
        .rounded(px(radius))
        .bg(Hsla::from(rgb(hue)).opacity(if active { 0.22 } else { 0.13 }))
        .border_1()
        .border_color(Hsla::from(rgb(hue)).opacity(if active { 0.42 } else { 0.24 }))
        .group_hover("project", move |s| s.bg(Hsla::from(rgb(hue)).opacity(0.24)))
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(hue))
        .child(glyph.with_size(px(icon_size)))
}

/// A project being dragged to a new place in the sidebar.
#[derive(Clone)]
struct DraggedProject {
    index: usize,
    name: String,
    hue: u32,
}
impl Render for DraggedProject {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        row()
            .h(px(32.))
            .px(px(10.))
            .gap(px(8.))
            .items_center()
            .rounded(px(colors.corner(8.)))
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .shadow_md()
            .opacity(0.92)
            .child(folder_badge(true, false, self.hue, 22., 13., true))
            .child(
                div()
                    .text_size(px(crate::theme::scaled_ui(13.)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(colors.text))
                    .child(self.name.clone()),
            )
    }
}

impl Workspace {
    fn project_menu(&mut self, index: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |cx: &App| {
            let Some(this) = weak.upgrade() else { return Vec::new() };
            let state = this.read(cx);
            let Some(project) = state.projects.get(index) else { return Vec::new() };
            let editors = state.editors.clone();
            let path = project.path.clone();
            let mut entries = vec![crate::menu::Entry::Label(project.name.clone().into())];
            let new_thread = weak.clone();
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("New thread").icon(Glyph::Compose).on_click(move |window, cx| {
                    let _ = new_thread.update(cx, |s, cx| s.new_thread_in_project(index, window, cx));
                }),
            ));
            let rename = weak.clone();
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Rename…").icon(Glyph::Pencil).on_click(move |window, cx| {
                    let _ = rename.update(cx, |s, cx| s.start_rename(index, position, window, cx));
                }),
            ));
            let emoji = weak.clone();
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Change emoji…").icon(Glyph::Sparkle).on_click(move |window, cx| {
                    let _ = emoji.update(cx, |s, cx| s.open_emoji_picker(index, position, window, cx));
                }),
            ));
            let add = weak.clone();
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Add folder…").icon(Glyph::FolderPlus).on_click(move |window, cx| {
                    let _ = add.update(cx, |s, cx| s.add_folders(index, window, cx));
                }),
            ));
            if let Some(path) = path {
                entries.push(crate::menu::Entry::Separator);
                let dev = weak.clone();
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new("Dev servers…").icon(Glyph::Play).on_click(move |_, cx| {
                        let _ = dev.update(cx, |s, cx| {
                            s.select_project(index, cx);
                            s.open_dev_servers(cx);
                        });
                    }),
                ));
                entries.push(reveal_item(&editors, &path));
                entries.push(open_with_item(&editors, &path, true));
            }
            let remove = weak.clone();
            entries.push(crate::menu::Entry::Separator);
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Remove from sidebar")
                    .icon(IconName::Close)
                    .on_click(move |_, cx| {
                        let _ = remove.update(cx, |s, cx| s.remove_project(index, cx));
                    }),
            ));
            entries
        });
        self.open_popover(
            true,
            "project-menu",
            position,
            Corner::TopLeft,
            200.,
            None,
            build,
            window,
            cx,
        );
    }

    /// Resolve a project insertion gap from the pointer at drop time using the
    /// last painted bounds of each visible project row or collapsed folder icon.
    fn project_drop_slot(&self, position: Point<Pixels>) -> Option<usize> {
        let visible: Vec<_> = self.visible_project_indices().collect();
        let bounds_map = self.project_bounds.borrow();
        let first = *visible.first()?;
        let first_id = self.projects.get(first)?.id;
        let chats = bounds_map.get(&first_id)?;

        // Chats is always first and never a drop target.
        if position.y <= chats.bottom() {
            return None;
        }

        for index in visible.iter().copied().skip(1) {
            let id = self.projects.get(index)?.id;
            let bounds = bounds_map.get(&id)?;
            if position.y <= bounds.center().y {
                return Some(index);
            }
        }

        visible.last().copied().map(|index| index + 1)
    }

    /// A right-click on a file or folder in the Files page.
    fn thread_menu(
        &mut self,
        proj_idx: usize,
        thread_idx: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(t) = self.projects.get(proj_idx).and_then(|p| p.threads.get(thread_idx)) else {
            return;
        };
        let pinned = t.is_pinned();
        let pin_limit_reached = !pinned && self.pinned_thread_count() >= 5;
        let thread_id = t.id;
        let deletable = self.project == proj_idx && self.can_delete_unused_thread(thread_id, cx);
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |_: &App| {
            let rename = weak.clone();
            let emoji = weak.clone();
            let toggle = weak.clone();
            let mut entries = vec![
                crate::menu::Entry::Item(
                    crate::menu::Item::new("Rename…")
                        .icon(Glyph::Pencil)
                        .on_click(move |window, cx| {
                            let _ = rename.update(cx, |s, cx| s.start_rename_thread(proj_idx, thread_idx, window, cx));
                        }),
                ),
                crate::menu::Entry::Item(
                    crate::menu::Item::new("Change emoji…")
                        .icon(Glyph::Sparkle)
                        .on_click(move |window, cx| {
                            let _ = emoji.update(cx, |s, cx| s.open_emoji_picker(proj_idx, position, window, cx));
                        }),
                ),
                crate::menu::Entry::Item(
                    crate::menu::Item::new(if pinned {
                        "Unpin thread"
                    } else if pin_limit_reached {
                        "Pin limit reached (5/5)"
                    } else {
                        "Pin thread"
                    })
                        .icon(Glyph::Pin)
                        .on_click(move |_, cx| {
                            let _ = toggle.update(cx, |s, cx| s.toggle_pin_thread(proj_idx, thread_idx, cx));
                        }),
                ),
            ];
            if deletable {
                let del = weak.clone();
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new("Delete new thread")
                        .icon(IconName::Delete)
                        .on_click(move |window, cx| {
                            let _ = del.update(cx, |s, cx| s.delete_unused_thread(thread_id, window, cx));
                        }),
                ));
            }
            entries
        });
        self.open_popover(
            true,
            "thread-menu",
            position,
            Corner::TopLeft,
            175.,
            None,
            build,
            window,
            cx,
        );
    }

    /// Collect active and recently finished threads across visible projects for the Agent Activity panel.
    fn collect_activity_entries(&self, colors: Palette) -> (Vec<ActivityEntry>, usize, usize) {
        let now_ms = crate::model::now_ms();
        let mut running_count = 0usize;
        let mut waiting_count = 0usize;
        let mut active_entries: Vec<ActivityEntry> = Vec::new();
        let mut recent_entries: Vec<ActivityEntry> = Vec::new();

        for proj_idx in self.visible_project_indices() {
            let p = &self.projects[proj_idx];
            let proj_hue = p.path.as_deref().map_or(colors.blue, |path| project_hue(colors, path));
            for (thread_idx, t) in p.threads.iter().enumerate() {
                let elapsed_ms = t
                    .active_turn_worked_ms_at(now_ms)
                    .map(|ms| ms as i64)
                    .unwrap_or_else(|| now_ms.saturating_sub(t.active_at.unwrap_or(now_ms)).max(0));
                let agent_glyph = agent_glyph(self.settings.agents.get(t.agent));
                let entry = ActivityEntry {
                    proj_idx,
                    thread_idx,
                    project_name: p.name.clone().into(),
                    thread_title: t.title.clone(),
                    agent_glyph,
                    project_hue: proj_hue,
                    state: t.state,
                    elapsed_ms,
                };
                match t.state {
                    ThreadState::Running => {
                        running_count += 1;
                        active_entries.push(entry);
                    }
                    ThreadState::Waiting => {
                        waiting_count += 1;
                        active_entries.push(entry);
                    }
                    _ => {
                        if t.active_at.is_some() {
                            recent_entries.push(entry);
                        }
                    }
                }
            }
        }

        active_entries.sort_by_key(|e| {
            let priority = match e.state {
                ThreadState::Waiting => 0,
                ThreadState::Running => 1,
                _ => 2,
            };
            (priority, std::cmp::Reverse(e.elapsed_ms))
        });

        let entries = if !active_entries.is_empty() {
            active_entries.into_iter().take(12).collect()
        } else {
            recent_entries.sort_by_key(|e| e.elapsed_ms);
            recent_entries.into_iter().take(12).collect()
        };

        (entries, running_count, waiting_count)
    }

    fn sidebar_activity_section(&self, colors: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let (entries, running_count, waiting_count) = self.collect_activity_entries(colors);
        let open = self.activity_panel_open;
        let max_elapsed = entries
            .iter()
            .map(|e| e.elapsed_ms)
            .max()
            .unwrap_or(1_000)
            .max(1_000);
        let entry_count = entries.len();

        let mut list = col().py(px(3.));
        if entries.is_empty() {
            list = list.child(
                row()
                    .px(px(10.))
                    .py(px(14.))
                    .gap(px(8.))
                    .justify_center()
                    .text_color(rgb(colors.muted))
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .child(icon(Glyph::Sparkle).size(px(13.)).text_color(rgb(colors.green)))
                    .child("All agents are ready"),
            );
        } else {
            for (idx, entry) in entries.into_iter().enumerate() {
                let is_first = idx == 0;
                let is_last = idx + 1 == entry_count;
                let ratio = (entry.elapsed_ms as f32 / max_elapsed as f32).clamp(0.10, 1.0);
                let is_live = matches!(entry.state, ThreadState::Running | ThreadState::Waiting);
                let bar_color = match entry.state {
                    ThreadState::Running => colors.orange,
                    ThreadState::Waiting => colors.blue,
                    ThreadState::Failed => colors.red,
                    _ => colors.green,
                };
                let status_label = match entry.state {
                    ThreadState::Running => "Working",
                    ThreadState::Waiting => "Needs you",
                    ThreadState::Done => "Done",
                    ThreadState::Failed => "Failed",
                    ThreadState::Idle => "Idle",
                };
                let proj_idx = entry.proj_idx;
                let thread_idx = entry.thread_idx;

                list = list.child(
                    row()
                        .id(("activity-row", idx))
                        .px(px(9.))
                        .py(px(6.))
                        .gap(px(8.))
                        .items_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.popover_hover)))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if s.project != proj_idx {
                                s.select_project(proj_idx, cx);
                            }
                            s.select_thread(thread_idx, cx);
                            cx.notify();
                        }))
                        .child(
                            col()
                                .w(px(22.))
                                .h(px(34.))
                                .items_center()
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .w(px(1.))
                                        .flex_1()
                                        .bg(if is_first {
                                            transparent_black()
                                        } else {
                                            Hsla::from(rgb(colors.border)).opacity(0.65)
                                        }),
                                )
                                .child(
                                    div()
                                        .relative()
                                        .size(px(22.))
                                        .rounded(px(6.))
                                        .bg(Hsla::from(rgb(entry.project_hue)).opacity(0.14))
                                        .border_1()
                                        .border_color(Hsla::from(rgb(entry.project_hue)).opacity(0.28))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            entry
                                                .agent_glyph
                                                .size(px(11.))
                                                .text_color(rgb(entry.project_hue)),
                                        )
                                        .when(is_live, |b| {
                                            b.child(
                                                div()
                                                    .absolute()
                                                    .top(px(-3.))
                                                    .right(px(-3.))
                                                    .child(pulsating_dot(("card-dot", idx), bar_color)),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .w(px(1.))
                                        .flex_1()
                                        .bg(if is_last {
                                            transparent_black()
                                        } else {
                                            Hsla::from(rgb(colors.border)).opacity(0.65)
                                        }),
                                ),
                        )
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    row()
                                        .gap(px(5.))
                                        .items_center()
                                        .child(
                                            one_line(entry.thread_title, 15.)
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(px(crate::theme::scaled_ui(12.)))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(colors.text)),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .font_family(mono())
                                                .text_size(px(crate::theme::scaled_mono(10.)))
                                                .text_color(rgb(if is_live { bar_color } else { colors.muted }))
                                                .child(format_elapsed(entry.elapsed_ms)),
                                        ),
                                )
                                .child(
                                    row()
                                        .gap(px(4.))
                                        .items_center()
                                        .when(!is_live, |r| {
                                            r.child(
                                                icon(if entry.state == ThreadState::Failed {
                                                    IconName::Close
                                                } else {
                                                    IconName::Check
                                                })
                                                .size(px(10.))
                                                .text_color(rgb(if entry.state == ThreadState::Failed {
                                                    colors.red
                                                } else {
                                                    colors.green
                                                })),
                                            )
                                        })
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                                .text_color(rgb(if is_live { bar_color } else { colors.quiet }))
                                                .truncate()
                                                .child(format!("{} · {}", entry.project_name, status_label)),
                                        )
                                        .when(is_live, |r| {
                                            r.child(
                                                div()
                                                    .w(px(34.))
                                                    .h(px(3.))
                                                    .flex_shrink_0()
                                                    .rounded_full()
                                                    .bg(Hsla::from(rgb(colors.row_border)).opacity(0.8))
                                                    .overflow_hidden()
                                                    .child(
                                                        div()
                                                            .h_full()
                                                            .w(relative(ratio))
                                                            .rounded_full()
                                                            .bg(rgb(bar_color)),
                                                    ),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            icon(IconName::ChevronRight)
                                .size(px(12.))
                                .text_color(rgb(colors.quiet)),
                        ),
                );
            }
        }

        let live_badge = match (waiting_count, running_count) {
            (w, _) if w > 0 => Some((format!("{w} waiting"), colors.blue, colors.blue_tint)),
            (_, r) if r > 0 => Some((format!("{r} live"), colors.orange, colors.amber_tint)),
            _ => None,
        };
        let has_overflow = entry_count > 4;

        col()
            .id("sidebar-activity-card")
            .debug_selector(|| "sidebar-activity-card".into())
            .flex_shrink_0()
            .w_full()
            .border_t_1()
            .border_color(Hsla::from(rgb(colors.row_border)).opacity(0.55))
            .child(
                row()
                    .id("sidebar-activity-header")
                    .h(px(32.))
                    .px(px(14.))
                    .justify_between()
                    .items_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.5)))
                    .on_click(cx.listener(|s, _, _, cx| s.toggle_activity_panel(cx)))
                    .child(
                        row()
                            .gap(px(6.))
                            .items_center()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(crate::theme::scaled_ui(12.)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.quiet))
                                    .child("Activity"),
                            )
                            .when_some(live_badge, |r, (text, fg, bg)| r.child(semantic_pill(text, fg, bg))),
                    )
                    .child(
                        icon(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronUp
                        })
                        .size(px(12.))
                        .text_color(rgb(colors.quiet)),
                    ),
            )
            .when(open, |section| {
                section.child(
                    div()
                        .relative()
                        .w_full()
                        .when(has_overflow, |d| d.h(px(184.)))
                        .child(
                            div()
                                .id("sidebar-activity-list")
                                .size_full()
                                .overflow_y_scroll()
                                .track_scroll(&self.activity_scroll)
                                .child(list),
                        )
                        .when(has_overflow, |d| d.slim_vertical_scrollbar(&self.activity_scroll)),
                )
            })
    }

    /// The thread at the top of the list as it's sorted.
    pub(super) fn first_listed(&self) -> usize {
        thread_order(&self.current_project().threads, self.settings.thread_sort, chrono::Local::now()).first().map_or(0, |(_, i)| *i)
    }

    /// The button that picks what orders the thread list.
    fn thread_sort_menu(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        let tip = match self.settings.thread_sort {
            ThreadSort::LastActive => "Sorted by last active",
            ThreadSort::Created => "Sorted by created",
        };
        let trigger = row()
            .id("thread-sort-button")
            .size(px(24.))
            .justify_center()
            .rounded(px(colors.corner(5.)))
            .cursor_pointer()
            .text_color(rgb(colors.muted))
            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
            .child(icon(IconName::SortDescending))
            .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx));
        self.popover_trigger("thread-sort", trigger, Corner::TopLeft, 180., None, |s, weak, _| {
            let item = |label: &'static str, sort: ThreadSort| {
                let weak = weak.clone();
                crate::menu::Entry::Item(crate::menu::Item::new(label).checked(s.settings.thread_sort == sort).on_click(move |_, cx| {
                    let _ = weak.update(cx, |s, cx| {
                        s.settings.thread_sort = sort;
                        let _ = s.settings.save();
                        cx.notify();
                    });
                }))
            };
            vec![
                crate::menu::Entry::Label("Sort threads by".into()),
                item("Last active", ThreadSort::LastActive),
                item("Created", ThreadSort::Created),
            ]
        }, cx)
    }

    /// Collapsed single-strip folder rail: shows colored project folders with count/live
    /// badges and opens a floating thread flyout card right beside any hovered or clicked folder.
    pub(super) fn rail(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let mut list = col()
            .id("rail-project-scroll")
            .debug_selector(|| "rail-project-scroll".into())
            .items_center()
            .pt_1()
            .gap(px(4.))
            .track_scroll(&self.rail_project_scroll);
        let visible_projects: Vec<_> = self.visible_project_indices().collect();
        let visible_project_count = visible_projects.len();
        for (visible_index, i) in visible_projects.into_iter().enumerate() {
            let p = &self.projects[i];
            let active = self.project == i;
            let flyout_open = self.rail_flyout.is_some_and(|(idx, _)| idx == i);
            let last = p.threads.iter().filter_map(|t| t.last_active()).max();
            let stale = last.is_some_and(|at| crate::model::now_ms() - at > STALE_MS);
            let hue = match p.path.as_deref() {
                Some(path) if !stale => project_hue(colors, path),
                None => colors.blue,
                _ => colors.muted,
            };
            let path_project = p.path.is_some();
            let dash = self.drop_slot.filter(|_| cx.has_active_drag()).and_then(|(from, slot)| {
                let still = slot == from || slot == from + 1;
                match () {
                    _ if still || !path_project => None,
                    _ if slot == i => Some(false),
                    _ if slot == i + 1 && visible_index + 1 == visible_project_count => Some(true),
                    _ => None,
                }
            });
            let review = p.threads.iter().any(|t| t.state == ThreadState::Waiting);
            let unread = p.threads.iter().filter(|t| t.unread).count();
            let thread_count = p.threads.len();
            let project_id = p.id;
            let bounds_store = self.project_bounds.clone();
            let item = row()
                .id(("rail-project", p.id))
                .debug_selector(move || format!("sidebar-project-{visible_index}"))
                .relative()
                .w(px(RAIL))
                .h(px(40.))
                .justify_center()
                .items_center()
                .cursor_pointer()
                .child(
                    canvas(
                        move |bounds, _, _| {
                            bounds_store.borrow_mut().insert(project_id, bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .when(active, |s| {
                    s.child(
                        div()
                            .absolute()
                            .left(px(2.))
                            .top(px(11.))
                            .w(px(3.))
                            .h(px(18.))
                            .rounded_full()
                            .bg(rgb(hue)),
                    )
                })
                .child(
                    div()
                        .relative()
                        .group("project")
                        .child(folder_badge(path_project, active || flyout_open, hue, 34., 16., active || flyout_open))
                        .map(|s| {
                            let at = |d: Div| d.absolute().top(px(-4.)).right(px(-5.));
                            let pill = |bg: u32, fg: u32, label: String| {
                                div()
                                    .min_w(px(16.))
                                    .h(px(16.))
                                    .px(px(4.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .bg(rgb(bg))
                                    .border_1()
                                    .border_color(rgb(colors.chrome))
                                    .font_family(mono())
                                    .text_color(rgb(fg))
                                    .text_size(px(crate::theme::scaled_mono(9.)))
                                    .font_weight(FontWeight::BOLD)
                                    .child(label)
                            };
                            let status_pill = |bg: u32, fg: u32, label: &'static str| {
                                div()
                                    .h(px(14.))
                                    .px(px(4.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .bg(rgb(bg))
                                    .border_1()
                                    .border_color(Hsla::from(rgb(fg)).opacity(0.45))
                                    .font_family(mono())
                                    .text_color(rgb(fg))
                                    .text_size(px(crate::theme::scaled_mono(8.5)))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(label)
                            };
                            let unread_text = if unread > 9 { "9+".to_string() } else { unread.to_string() };
                            let total_text = if thread_count > 99 { "99+".to_string() } else { thread_count.to_string() };
                            match (unread > 0, review, thread_count > 0) {
                                (true, _, _) => s.child(at(pill(colors.blue, colors.primary_text, unread_text))),
                                (false, true, _) => s.child(at(status_pill(colors.blue_tint, colors.blue, "wait"))),
                                (false, false, true) => s.child(at(pill(colors.panel, colors.muted, total_text))),
                                _ => s,
                            }
                        }),
                )
                .map(|s| match dash {
                    Some(below) => s.child(
                        div()
                            .absolute()
                            .left(px((RAIL - 24.) / 2.))
                            .when(below, |s| s.bottom(px(-2.5)))
                            .when(!below, |s| s.top(px(-2.5)))
                            .w(px(24.))
                            .h(px(3.))
                            .rounded_full()
                            .bg(rgb(colors.blue)),
                    ),
                    None => s,
                })
                .on_hover(cx.listener(move |s, hovered: &bool, _, cx| {
                    if cx.has_active_drag() {
                        return;
                    }
                    if *hovered {
                        if s.rail_flyout_suppressed_until.is_some_and(|until| Instant::now() < until) {
                            return;
                        }
                        if s.rail_flyout.map(|(idx, _)| idx) != Some(i) {
                            s.rail_flyout = Some((i, false));
                            cx.notify();
                        }
                    } else if s.rail_flyout == Some((i, false)) {
                        let weak = cx.weak_entity();
                        cx.spawn(async move |_, cx| {
                            cx.background_executor().timer(Duration::from_millis(110)).await;
                            let _ = weak.update(cx, |s, cx| {
                                if s.rail_flyout == Some((i, false)) && !s.rail_flyout_hovered {
                                    s.rail_flyout = None;
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                }))
                .on_click(cx.listener(move |s, _, _, cx| {
                    if s.rail_flyout_dismissed
                        .take()
                        .is_some_and(|(idx, at)| idx == i && at.elapsed() < Duration::from_millis(380))
                    {
                        s.select_project(i, cx);
                        s.rail_flyout = None;
                        s.rail_flyout_hovered = false;
                        cx.notify();
                        return;
                    }
                    s.select_project(i, cx);
                    s.rail_flyout = match s.rail_flyout {
                        Some((idx, true)) if idx == i => None,
                        _ => Some((i, true)),
                    };
                    cx.notify();
                }))
                .on_drag_move(cx.listener(move |s, e: &DragMoveEvent<DraggedProject>, _, cx| {
                    s.rail_flyout = None;
                    if !e.bounds.contains(&e.event.position) {
                        return;
                    }
                    if !path_project {
                        if s.drop_slot.take().is_some() {
                            cx.notify();
                        }
                        return;
                    }
                    let below = e.event.position.y > e.bounds.center().y;
                    let slot = Some((e.drag(cx).index, i + below as usize));
                    if s.drop_slot != slot {
                        s.drop_slot = slot;
                        cx.notify();
                    }
                }))
                .when(path_project, |s| {
                    let dragged = DraggedProject { index: i, name: p.name.clone(), hue };
                    s.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, _, cx| {
                            if s.drop_slot.take().is_some() {
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_down(MouseButton::Right, cx.listener(move |s, e: &MouseDownEvent, window, cx| {
                        s.rail_flyout = None;
                        s.project_menu(i, e.position, window, cx);
                    }))
                    .on_drag(dragged, |d, _, _, cx| cx.new(|_| d.clone()))
                });
            if !path_project {
                list = list.child(
                    col()
                        .items_center()
                        .child(item)
                        .child(div().w(px(22.)).h(px(1.)).my(px(4.)).bg(Hsla::from(rgb(colors.row_border)).opacity(0.7))),
                );
            } else {
                list = list.child(item);
            }
        }
        list = list.child(
            row().w(px(RAIL)).h(px(40.)).justify_center().items_center().child(
                div()
                    .id("rail-add-project")
                    .debug_selector(|| "rail-add-project".into())
                    .size(px(32.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(colors.corner(9.)))
                    .text_color(rgb(colors.muted))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .child(icon(Glyph::FolderPlus).size(px(15.)))
                    .tooltip(|w, cx| Tooltip::new("Add project · ⌘ O").build(w, cx))
                    .on_click(cx.listener(|s, _, w, cx| s.add_project(&AddProject, w, cx))),
            ),
        );
        col()
            .id("rail-sidebar")
            .debug_selector(|| "rail-sidebar".into())
            .w(px(RAIL))
            .h_full()
            .flex_shrink_0()
            .bg(colors.shell_bg())
            .border_r_1()
            .border_color(rgb(colors.border))
            .child(
                col()
                    .flex_shrink_0()
                    .items_center()
                    .pt(px(8.))
                    .gap(px(4.))
                    .child(
                        div()
                            .id("sidebar-new-thread")
                            .debug_selector(|| "sidebar-new-thread".into())
                            .size(px(30.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(colors.corner(8.)))
                            .text_color(rgb(colors.muted))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                            .tooltip(|w, cx| Tooltip::new("New thread · ⌘ N").build(w, cx))
                            .child(icon(IconName::Plus).size(px(14.)))
                            .on_click(cx.listener(|s, _, w, cx| s.new_thread(&NewThread, w, cx))),
                    )
                    .child(div().w(px(22.)).h(px(1.)).mt(px(2.)).bg(Hsla::from(rgb(colors.row_border)).opacity(0.7))),
            )
            .child(
                div()
                    .id("rail-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .on_drop(cx.listener(|s, d: &DraggedProject, window, cx| {
                        s.drop_slot = None;
                        let slot = s.project_drop_slot(window.mouse_position());
                        if let Some(slot) = slot
                            .filter(|slot| d.index > 0 && *slot > 0 && *slot <= s.projects.len())
                        {
                            s.move_project(d.index, if slot > d.index { slot - 1 } else { slot }, cx);
                        } else {
                            cx.notify();
                        }
                    }))
                    .child(list),
            )
            .child(
                col()
                    .flex_shrink_0()
                    .py(px(6.))
                    .gap(px(4.))
                    .items_center()
                    .justify_center()
                    .border_t_1()
                    .border_color(Hsla::from(rgb(colors.row_border)).opacity(0.5))
                    .child({
                        let (theme_icon, tip) = if colors.dark {
                            (IconName::Sun, "Switch to Light mode")
                        } else {
                            (IconName::Moon, "Switch to Dark mode")
                        };
                        icon_button(colors, "toggle-theme", theme_icon, tip)
                            .debug_selector(|| "toggle-theme".into())
                            .on_click(cx.listener(|s, _, w, cx| s.toggle_light_dark(w, cx)))
                    })
                    .child(
                        icon_button(colors, "rail-open-prefs", IconName::Settings, "Settings · ⌘ ,")
                            .debug_selector(|| "rail-open-prefs".into())
                            .on_click(cx.listener(|s, e: &ClickEvent, w, cx| {
                                s.open_prefs_from_click(!e.is_keyboard(), w, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    /// Floating thread list card shown right beside a hovered or clicked folder icon
    /// when the sidebar is collapsed into the narrow folder strip.
    pub(super) fn rail_flyout_view(&self, cx: &mut Context<Self>) -> Option<(Point<Pixels>, AnyElement)> {
        if self.threads_open || self.prefs_open || self.launcher.open {
            return None;
        }
        let (proj_idx, pinned) = self.rail_flyout?;
        let p = self.projects.get(proj_idx)?;
        let colors = palette(cx);
        let now_ms = crate::model::now_ms();
        let now = chrono::Local::now();
        let pos = self
            .project_bounds
            .borrow()
            .get(&p.id)
            .map_or(point(px(RAIL + 6.), px(48.)), |b| point(b.right() + px(6.), b.top()));

        let path_project = p.path.is_some();
        let hue = match p.path.as_deref() {
            Some(path) => project_hue(colors, path),
            None => colors.blue,
        };
        let title = if path_project { p.name.clone() } else { "Chats".to_string() };
        let ordered = thread_order(&p.threads, self.settings.thread_sort, now);
        let active_row_bg = if colors.dark { colors.popover_hover } else { colors.panel };

        let mut rows = col().py(px(4.)).gap(px(2.));
        if ordered.is_empty() {
            rows = rows.child(
                div()
                    .px(px(12.))
                    .py(px(10.))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .text_color(rgb(colors.muted))
                    .child("No threads yet"),
            );
        } else {
            let mut section = None;
            for (idx, (day, ti)) in ordered.into_iter().enumerate() {
                if section != Some(day) {
                    section = Some(day);
                    rows = rows.child(
                        div()
                            .px(px(12.))
                            .pt(px(if idx == 0 { 4. } else { 10. }))
                            .pb(px(2.))
                            .text_size(px(crate::theme::scaled_ui(10.)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.quiet))
                            .child(day.title()),
                    );
                }
                let t = &p.threads[ti];
                let active = self.project == proj_idx && self.thread == ti;
                rows = rows.child(
                    row()
                        .id(("flyout-thread", (proj_idx * 100_000) + ti))
                        .h(px(32.))
                        .mx(px(6.))
                        .px(px(8.))
                        .gap(px(8.))
                        .items_center()
                        .rounded(px(colors.corner(8.)))
                        .cursor_pointer()
                        .text_color(rgb(if active { colors.text } else { colors.muted }))
                        .when(active, |s| s.bg(rgb(active_row_bg)).font_weight(FontWeight::MEDIUM))
                        .when(!active, |s| s.hover(|s| s.bg(rgb(colors.popover_hover)).text_color(rgb(colors.text))))
                        .child(
                            div()
                                .size(px(20.))
                                .flex_shrink_0()
                                .rounded(px(colors.corner(5.)))
                                .bg(Hsla::from(rgb(colors.panel)).opacity(0.85))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(state_mark(colors, t.state, t.unread)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(crate::theme::scaled_ui(13.)))
                                .line_height(px(18.))
                                .child(p.emoji.clone()),
                        )
                        .child(one_line(t.title.clone(), 17.).flex_1().min_w_0())
                        .map(|s| {
                            if t.state == ThreadState::Running {
                                s.child(working_dots(("rail-live-dot", t.id), colors.blue))
                            } else if t.state == ThreadState::Waiting {
                                s.child(pulsating_dot(("rail-wait-dot", t.id), colors.blue))
                            } else if t.unread && !active {
                                s.child(semantic_pill("new", colors.blue, colors.blue_tint))
                            } else if let Some(at) = t.last_active() {
                                s.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(mono())
                                        .text_size(px(crate::theme::scaled_mono(11.)))
                                        .text_color(rgb(colors.quiet))
                                        .child(short_age(at, now_ms)),
                                )
                            } else {
                                s
                            }
                        })
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if s.project != proj_idx {
                                s.select_project(proj_idx, cx);
                            }
                            s.select_thread(ti, cx);
                            s.rail_flyout = None;
                            s.rail_flyout_hovered = false;
                            cx.notify();
                        })),
                );
            }
        }

        let card = col()
            .id("rail-project-flyout")
            .occlude()
            .w(px(268.))
            .max_h(px(380.))
            .rounded(px(colors.corner(12.)))
            .map(|s| colors.frosted(s, colors.popover_bg(), px(colors.corner(12.))))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .shadow_lg()
            .overflow_hidden()
            .on_mouse_down_out(cx.listener(move |s, _, _, cx| {
                if s.rail_flyout.is_some() {
                    s.rail_flyout_dismissed = Some((proj_idx, Instant::now()));
                    s.rail_flyout = None;
                    s.rail_flyout_hovered = false;
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(move |s, hovered: &bool, _, cx| {
                s.rail_flyout_hovered = *hovered;
                if !*hovered && !pinned {
                    s.rail_flyout = None;
                }
                cx.notify();
            }))
            .child(
                row()
                    .flex_shrink_0()
                    .px(px(10.))
                    .py(px(8.))
                    .gap(px(8.))
                    .items_center()
                    .border_b_1()
                    .border_color(Hsla::from(rgb(colors.row_border)).opacity(0.6))
                    .child(folder_badge(path_project, true, hue, 22., 13., true))
                    .child(
                        one_line(title, 18.)
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(colors.text)),
                    )
                    .child(
                        div()
                            .id("flyout-new-thread")
                            .size(px(24.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(colors.corner(6.)))
                            .text_color(rgb(colors.muted))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(colors.popover_hover)).text_color(rgb(colors.text)))
                            .tooltip(|w, cx| Tooltip::new("New thread in project").build(w, cx))
                            .child(icon(IconName::Plus).size(px(13.)))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if s.project != proj_idx {
                                    s.select_project(proj_idx, cx);
                                }
                                s.rail_flyout = None;
                                s.rail_flyout_hovered = false;
                                s.rail_flyout_suppressed_until = Some(Instant::now() + Duration::from_millis(350));
                                s.new_thread(&NewThread, w, cx);
                            })),
                    ),
            )
            .child(div().id("rail-flyout-scroll").flex_1().min_h_0().overflow_y_scroll().child(rows))
            .into_any_element();

        Some((pos, card))
    }

    fn render_sidebar_thread_entry(
        &self,
        colors: Palette,
        active_row_bg: u32,
        proj_idx: usize,
        ti: usize,
        soft_tail: bool,
        in_pinned_section: bool,
        now_ms: i64,
        hits: Option<&search::Results>,
        cx: &mut Context<Self>,
    ) -> (Div, f32) {
        let p = &self.projects[proj_idx];
        let t = &p.threads[ti];
        let active_project = self.project == proj_idx;
        let active = active_project && self.thread == ti;
        let pinned = t.is_pinned();
        let pin_limit_reached = !pinned && self.pinned_thread_count() >= 5;
        let deletable = active_project && self.can_delete_unused_thread(t.id, cx);
        let delete_armed = self.thread_delete_armed == Some(t.id);
        let stale = !active
            && !pinned
            && !t.unread
            && !t.state.busy()
            && t.last_active().is_some_and(|at| now_ms - at > STALE_THREAD_MS);
        let proj_label = if p.path.is_some() { p.name.as_str() } else { "Chats" };
        let state_label = match t.state {
            ThreadState::Running => "Working",
            ThreadState::Waiting => "Waiting for your answer",
            ThreadState::Done => "Finished",
            ThreadState::Failed => "Failed",
            ThreadState::Idle => "Idle",
        };
        let thread_tip = if in_pinned_section {
            format!("{} · {} · {}", proj_label, self.agent_name(t), state_label)
        } else {
            format!("{} · {}", self.agent_name(t), state_label)
        };
        let row_id: ElementId = if in_pinned_section {
            ("pinned-thread", (proj_idx * 100_000) + ti).into()
        } else if active_project {
            ("thread", ti).into()
        } else {
            ("proj-thread", (proj_idx * 100_000) + ti).into()
        };
        let renaming = self.renaming_thread == Some((proj_idx, ti));

        if renaming {
            let edit_row = row()
                .id(row_id)
                .occlude()
                .h(px(30.))
                .px(px(6.))
                .gap(px(6.))
                .items_center()
                .rounded(px(colors.corner(7.)))
                .bg(rgb(active_row_bg))
                .border_1()
                .border_color(rgb(colors.blue))
                .on_mouse_down_out(cx.listener(|s, _, window, cx| s.finish_rename_thread(true, window, cx)))
                .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                    if e.keystroke.key == "escape" {
                        cx.stop_propagation();
                        s.finish_rename_thread(false, window, cx);
                    }
                }))
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(crate::theme::scaled_ui(13.)))
                        .line_height(px(18.))
                        .child(p.emoji.clone()),
                )
                .child(
                    Input::new(&self.thread_rename_input)
                        .flex_1()
                        .small()
                        .appearance(false)
                        .p_0(),
                );
            return (div().child(edit_row), 31.);
        }

        let emoji_id: ElementId = (
            "thread-emoji",
            (proj_idx * 100_000) + ti + if in_pinned_section { 50_000_000 } else { 0 },
        )
            .into();
        let token_badge = t
            .latest_audit
            .as_ref()
            .and_then(|audit| format_token_badge(audit.used_tokens));
        let thread_row = row()
            .id(row_id)
            .group("thread-row")
            .h(px(30.))
            .px(px(8.))
            .gap(px(6.))
            .items_center()
            .rounded(px(colors.corner(7.)))
            .cursor_pointer()
            .text_color(rgb(if active { colors.text } else { colors.muted }))
            .when(active, |s| s.bg(rgb(active_row_bg)).font_weight(FontWeight::MEDIUM))
            .when(!active, |s| s.hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text))))
            .when(stale, |s| s.opacity(0.6))
            .when(!stale && !active && soft_tail, |s| s.opacity(0.82))
            .child(
                div()
                    .id(emoji_id)
                    .flex_shrink_0()
                    .w(px(18.))
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .text_size(px(crate::theme::scaled_ui(13.)))
                    .line_height(px(18.))
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .tooltip(|w, cx| Tooltip::new("Change project emoji").build(w, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |s, e: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        s.open_emoji_picker(proj_idx, e.position(), window, cx);
                    }))
                    .child(p.emoji.clone()),
            )
            .child(
                one_line(t.title.clone(), 18.)
                    .flex_1()
                    .min_w_0()
                    .text_size(px(crate::theme::scaled_ui(13.))),
            )
            .when_some(token_badge, |s, badge| {
                s.child(
                    div()
                        .flex_shrink_0()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(Hsla::from(rgb(colors.border)).opacity(0.45))
                        .text_size(px(crate::theme::scaled_ui(10.)))
                        .line_height(px(13.))
                        .text_color(rgb(colors.quiet))
                        .child(badge),
                )
            })
            .child(
                compact_icon_button(
                    colors,
                    ("pin-thread-btn", (proj_idx * 100_000) + ti),
                    Glyph::Pin,
                    if pinned {
                        "Unpin thread"
                    } else if pin_limit_reached {
                        "Pin limit reached (max 5)"
                    } else {
                        "Pin thread"
                    },
                )
                .debug_selector(move || format!("pin-thread-{proj_idx}-{ti}"))
                .opacity(0.)
                .group_hover("thread-row", |s| s.opacity(if pin_limit_reached { 0.35 } else { 1. }))
                .when(pinned, |s| s.text_color(rgb(colors.blue)))
                .on_click(cx.listener(move |s, _, _, cx| {
                    cx.stop_propagation();
                    s.toggle_pin_thread(proj_idx, ti, cx);
                })),
            )
            .when(deletable, |s| {
                let id = t.id;
                s.child(
                    compact_icon_button(
                        colors,
                        ("delete-unused-thread", id),
                        if delete_armed { IconName::Check } else { IconName::Delete },
                        if delete_armed { "Confirm delete new thread" } else { "Delete new thread" },
                    )
                    .debug_selector(move || format!("delete-unused-thread-{id}"))
                    .when(delete_armed, |s| s.text_color(rgb(colors.red)))
                    .on_click(cx.listener(move |s, _, window, cx| {
                        cx.stop_propagation();
                        s.delete_unused_thread(id, window, cx);
                    })),
                )
            })
            .map(|s| {
                if t.state == ThreadState::Running {
                    s.child(working_dots(("sidebar-live-dot", t.id), colors.blue))
                } else if t.state == ThreadState::Waiting {
                    s.child(pulsating_dot(("sidebar-wait-dot", t.id), colors.blue))
                } else if t.unread && !active {
                    s.child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(rgb(colors.green)))
                } else {
                    s
                }
            })
            .tooltip(move |w, cx| Tooltip::new(thread_tip.clone()).build(w, cx))
            .on_mouse_down(MouseButton::Right, cx.listener(move |s, e: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                s.thread_menu(proj_idx, ti, e.position, window, cx);
            }))
            .on_click(cx.listener(move |s, e: &ClickEvent, window, cx| {
                if e.click_count() == 2 {
                    s.start_rename_thread(proj_idx, ti, window, cx);
                    return;
                }
                if s.project != proj_idx {
                    s.select_project(proj_idx, cx);
                }
                s.select_thread(ti, cx);
            }));

        if active_project
            && let Some(hit) = hits.and_then(|h| h.get(t.id))
        {
            let mut height = 32. + (hit.snippets.len() as f32) * 38. + 6.;
            let mut group = col().mb_1().pl(px(28.)).pr_2().gap(px(2.));
            for (n, snippet) in hit.snippets.iter().enumerate() {
                let marks = snippet
                    .marks
                    .iter()
                    .map(|m| {
                        (
                            m.clone(),
                            HighlightStyle {
                                color: Some(rgb(colors.text).into()),
                                font_weight: Some(FontWeight::SEMIBOLD),
                                ..Default::default()
                            },
                        )
                    })
                    .collect::<Vec<_>>();
                group = group.child(
                    div()
                        .id(SharedString::from(format!("hit-{}-{n}", t.id)))
                        .px_1()
                        .py(px(2.))
                        .rounded(px(4.))
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(rgb(colors.muted))
                        .line_clamp(3)
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)))
                        .child(StyledText::new(snippet.text.clone()).with_highlights(marks))
                        .on_click(cx.listener({
                            let (block, nth) = (snippet.block, snippet.nth);
                            move |s, _, _, cx| s.reveal_hit(ti, block, nth, cx)
                        })),
                );
            }
            if hit.more > 0 {
                group = group.child(
                    div()
                        .px_1()
                        .text_size(px(11.))
                        .text_color(rgb(colors.quiet))
                        .child(format!(
                            "{} more match{}",
                            hit.more,
                            if hit.more == 1 { "" } else { "es" }
                        )),
                );
                height += 18.;
            }
            return (col().gap(px(1.)).child(thread_row).child(group), height);
        }

        (div().child(thread_row), 31.)
    }

    /// Compact 17-week activity heatmap at the top of the sidebar, matching the overview style.
    fn sidebar_mini_activity(&self, colors: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        use chrono::Datelike;
        const MINI_WEEKS: usize = 17;
        const CELL: f32 = 9.;
        const GAP: f32 = 3.;
        let level_color = |level: u8| -> Rgba {
            match level {
                0 => super::dashboard::mix(colors.background, colors.row_border, 0.55),
                1 => super::dashboard::mix(colors.row_border, colors.blue, 0.28),
                2 => super::dashboard::mix(colors.row_border, colors.blue, 0.52),
                3 => super::dashboard::mix(colors.row_border, colors.blue, 0.76),
                _ => rgb(colors.blue),
            }
        };

        let stats = self
            .dashboard
            .as_ref()
            .and_then(|d| d.stats.as_ref())
            .or(self.sidebar_stats.as_ref());

        let mut months: Vec<AnyElement> = Vec::new();
        let columns: Vec<Div> = if let Some(s) = stats {
            let total_weeks = s.heat.len() / 7;
            let start_week = total_weeks.saturating_sub(MINI_WEEKS);
            let shown_weeks = total_weeks - start_week;
            let mut last_month = None;
            for (offset, w) in (start_week..total_weeks).enumerate() {
                if offset + 2 > shown_weeks {
                    break;
                }
                let day = s.heat[w * 7].date;
                if last_month != Some(day.month()) && (offset == 0 || day.day() <= 7) {
                    last_month = Some(day.month());
                    months.push(
                        div()
                            .absolute()
                            .left(px(offset as f32 * (CELL + GAP)))
                            .text_size(px(crate::theme::scaled_ui(9.)))
                            .text_color(rgb(colors.quiet))
                            .child(day.format("%b").to_string())
                            .into_any_element(),
                    );
                }
            }
            (start_week..total_weeks)
                .map(|w| {
                    col().gap(px(GAP)).children((0..7).map(|d| {
                        let i = w * 7 + d;
                        let day = &s.heat[i];
                        let cell = div().id(("mini-heat", i)).size(px(CELL)).rounded(px(2.));
                        if day.future {
                            return cell.border_1().border_dashed().border_color(rgb(colors.row_border));
                        }
                        let tip = day.clone();
                        cell.bg(level_color(s.level(day)))
                            .hover(|s| s.border_1().border_color(rgb(colors.text)))
                            .tooltip(move |w, cx| {
                                let tip = tip.clone();
                                Tooltip::element(move |_, _| super::dashboard::heat_tip(colors, &tip)).build(w, cx)
                            })
                    }))
                })
                .collect()
        } else {
            (0..MINI_WEEKS)
                .map(|w| {
                    col().gap(px(GAP)).children((0..7).map(|d| {
                        div()
                            .id(("mini-heat-empty", w * 7 + d))
                            .size(px(CELL))
                            .rounded(px(2.))
                            .bg(level_color(0))
                    }))
                })
                .collect()
        };

        let days = col()
            .w(px(22.))
            .flex_shrink_0()
            .gap(px(GAP))
            .children(["", "Mon", "", "Wed", "", "Fri", ""].map(|t| {
                div()
                    .h(px(CELL))
                    .text_size(px(crate::theme::scaled_ui(8.5)))
                    .line_height(px(CELL))
                    .text_color(rgb(colors.quiet))
                    .child(t)
            }));

        let footer = row()
            .mt(px(5.))
            .items_center()
            .justify_between()
            .child(
                div()
                    .id("sidebar-activity-open")
                    .text_size(px(crate::theme::scaled_ui(10.)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(colors.quiet))
                    .cursor_pointer()
                    .hover(|s| s.text_color(rgb(colors.text)))
                    .tooltip(|w, cx| Tooltip::new("Open activity dashboard").build(w, cx))
                    .on_click(cx.listener(|s, _, _, cx| s.toggle_dashboard(true, cx)))
                    .child("Activity"),
            )
            .child(
                row()
                    .items_center()
                    .gap(px(2.5))
                    .text_size(px(crate::theme::scaled_ui(9.)))
                    .text_color(rgb(colors.quiet))
                    .child(div().mr(px(2.)).child("Less"))
                    .children((0..5).map(|l| div().size(px(CELL)).rounded(px(2.)).bg(level_color(l))))
                    .child(div().ml(px(2.)).child("More")),
            );

        col()
            .id("sidebar-mini-activity")
            .debug_selector(|| "sidebar-mini-activity".into())
            .flex_shrink_0()
            .px(px(12.))
            .pt(px(10.))
            .pb(px(6.))
            .border_b_1()
            .border_color(Hsla::from(rgb(colors.row_border)).opacity(0.45))
            .child(
                row()
                    .child(div().w(px(22.)).flex_shrink_0())
                    .child(div().relative().flex_1().h(px(12.)).children(months)),
            )
            .child(
                row()
                    .mt(px(3.))
                    .items_start()
                    .child(days)
                    .child(row().gap(px(GAP)).children(columns)),
            )
            .child(footer)
    }

    fn set_sidebar_filter(&mut self, filter: SidebarThreadFilter, cx: &mut Context<Self>) {
        if self.sidebar_filter != filter {
            self.sidebar_filter = filter;
            cx.notify();
        }
    }

    fn sidebar_filter_counts(&self) -> [usize; 5] {
        let mut counts = [0usize; 5];
        for proj_idx in self.visible_project_indices() {
            for t in &self.projects[proj_idx].threads {
                counts[0] += 1;
                if t.state.busy() {
                    counts[1] += 1;
                }
                if t.unread {
                    counts[2] += 1;
                }
                if t.pinned_at.is_some() {
                    counts[3] += 1;
                }
                if is_heavy_thread(t) {
                    counts[4] += 1;
                }
            }
        }
        counts
    }

    fn render_sidebar_filter_pills(&self, colors: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let counts = self.sidebar_filter_counts();
        let track_bg = Hsla::from(rgb(colors.border)).opacity(if colors.dark { 0.35 } else { 0.45 });
        let active_bg = if colors.dark { colors.selected } else { colors.panel };
        let count_bg = Hsla::from(rgb(colors.border)).opacity(if colors.dark { 0.65 } else { 0.55 });

        row()
            .id("sidebar-thread-filters")
            .debug_selector(|| "sidebar-thread-filters".into())
            .w_full()
            .flex_shrink_0()
            .px(px(12.))
            .pt(px(8.))
            .pb(px(4.))
            .items_center()
            .justify_center()
            .child(
                row()
                    .p(px(2.))
                    .gap(px(2.))
                    .rounded_full()
                    .bg(track_bg)
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .items_center()
                    .children(SidebarThreadFilter::ALL.iter().enumerate().map(|(i, &filter)| {
                        let active = self.sidebar_filter == filter;
                        let count = counts[i];
                        let accent = match filter {
                            SidebarThreadFilter::All => colors.blue,
                            SidebarThreadFilter::Live => colors.orange,
                            SidebarThreadFilter::Unread => colors.green,
                            SidebarThreadFilter::Pinned => colors.amber,
                            SidebarThreadFilter::Heavy => colors.amber,
                        };
                        let label = filter.label();
                        let pill = row()
                            .id(("sidebar-filter-pill", i))
                            .debug_selector(move || format!("sidebar-filter-{}", label.to_lowercase()))
                            .h(px(24.))
                            .rounded_full()
                            .items_center()
                            .justify_center()
                            .when(active, |s| {
                                s.px(px(8.))
                                    .gap(px(5.))
                                    .bg(rgb(active_bg))
                                    .border_1()
                                    .border_color(rgb(colors.row_border))
                                    .child(
                                        icon(filter.glyph())
                                            .size(px(12.))
                                            .text_color(rgb(accent)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(11.5)))
                                            .line_height(px(14.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text))
                                            .child(label),
                                    )
                                    .child(
                                        row()
                                            .h(px(16.))
                                            .min_w(px(16.))
                                            .px(px(5.))
                                            .rounded_full()
                                            .bg(count_bg)
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(crate::theme::scaled_ui(10.)))
                                            .line_height(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.muted))
                                            .child(count.to_string()),
                                    )
                            })
                            .when(!active, |s| {
                                s.w(px(24.))
                                    .cursor_pointer()
                                    .text_color(rgb(colors.quiet))
                                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(format!("{label} ({count})")).build(w, cx)
                                    })
                                    .child(icon(filter.glyph()).size(px(12.)))
                            })
                            .on_click(cx.listener(move |s, _, _, cx| s.set_sidebar_filter(filter, cx)));
                        pill
                    })),
            )
    }

    /// Expanded single-column sidebar inspired by Kubilay Sapayer's Project Panel UI:
    /// collapsible colored project folders with nested indented threads, plus a cross-project
    /// Recent section below and a unified Settings footer.
    pub(super) fn threads_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let query = self.thread_search.read(cx).value().trim().to_string();
        let q = query.to_lowercase();
        let hits = self.thread_hits.as_ref().filter(|r| r.project == self.project && r.query == query);
        let searching = !q.is_empty() && hits.is_none();
        let now_ms = crate::model::now_ms();
        let now = chrono::Local::now();
        let active_row_bg = if colors.dark { colors.selected } else { colors.panel };

        let visible_projects: Vec<_> = self.visible_project_indices().collect();
        let visible_project_count = visible_projects.len();

        let mut pinned_section = col().flex_shrink_0().pt(px(4.)).gap(px(2.));

        // Collapsible "Pinned" section at the top of the sidebar
        let mut pinned_threads: Vec<(i64, usize, usize)> = Vec::new();
        for &proj_idx in &visible_projects {
            let p = &self.projects[proj_idx];
            let active_project = self.project == proj_idx;
            for (ti, t) in p.threads.iter().enumerate() {
                let Some(pinned_at) = t.pinned_at else { continue };
                if !self.sidebar_filter.matches(t) {
                    continue;
                }
                if !q.is_empty() {
                    let content_hit = active_project && hits.and_then(|h| h.get(t.id)).is_some();
                    if !content_hit
                        && search::find(&t.title, &q).is_empty()
                        && search::find(&p.name, &q).is_empty()
                    {
                        continue;
                    }
                }
                pinned_threads.push((pinned_at, proj_idx, ti));
            }
        }
        pinned_threads.sort_by(|a, b| b.0.cmp(&a.0));

        let filter_active = self.sidebar_filter != SidebarThreadFilter::All;
        let pinned_expanded = if !q.is_empty()
            || matches!(
                self.sidebar_filter,
                SidebarThreadFilter::Live | SidebarThreadFilter::Unread | SidebarThreadFilter::Heavy
            )
        {
            !pinned_threads.is_empty()
        } else if self.sidebar_filter == SidebarThreadFilter::Pinned {
            true
        } else {
            self.pinned_open
        };

        let mut any_search_match = (!q.is_empty() || filter_active) && !pinned_threads.is_empty();

        if (q.is_empty()
            && !matches!(
                self.sidebar_filter,
                SidebarThreadFilter::Live | SidebarThreadFilter::Unread | SidebarThreadFilter::Heavy
            ))
            || !pinned_threads.is_empty()
        {
            pinned_section = pinned_section.child(
                row()
                    .id("sidebar-pinned-header")
                    .debug_selector(|| "sidebar-pinned-header".into())
                    .px(px(14.))
                    .pt(px(6.))
                    .pb(px(4.))
                    .gap(px(5.))
                    .items_center()
                    .cursor_pointer()
                    .text_color(rgb(colors.quiet))
                    .hover(|s| s.text_color(rgb(colors.text)))
                    .on_click(cx.listener(|s, _, _, cx| s.toggle_pinned_section(cx)))
                    .child(
                        div()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .font_weight(FontWeight::MEDIUM)
                            .child("Pinned"),
                    )
                    .child(
                        icon(if pinned_expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(12.)),
                    ),
            );

            if pinned_expanded {
                let mut pinned_list = col().mx(px(8.)).pb(px(6.)).gap(px(1.));
                if pinned_threads.is_empty() {
                    pinned_list = pinned_list.child(
                        div()
                            .px(px(8.))
                            .py(px(4.))
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .text_color(rgb(colors.quiet))
                            .child("No pinned threads"),
                    );
                } else {
                    for (_, proj_idx, ti) in pinned_threads {
                        let (entry, _) = self.render_sidebar_thread_entry(
                            colors,
                            active_row_bg,
                            proj_idx,
                            ti,
                            false,
                            true,
                            now_ms,
                            hits,
                            cx,
                        );
                        pinned_list = pinned_list.child(entry);
                    }
                }
                pinned_section = pinned_section.child(pinned_list);
            }
        }

        let projects_open = if !q.is_empty() || filter_active {
            true
        } else {
            self.projects_open
        };
        let projects_closing = q.is_empty() && !filter_active && !projects_open && self.projects_closing.is_some();

        let any_project_expanded = visible_projects
            .iter()
            .any(|&i| self.expanded_projects.contains(&self.projects[i].id));

        // Collapsible "Projects" section header with chevron, collapse/expand all, and FolderPlus button
        let projects_header = row()
            .id("sidebar-projects-header")
            .debug_selector(|| "sidebar-projects-header".into())
            .flex_shrink_0()
                .pl(px(14.))
                .pr(px(18.))
                .pt(px(10.))
                .pb(px(4.))
                .items_center()
                .justify_between()
                .cursor_pointer()
                .text_color(rgb(colors.quiet))
                .hover(|s| s.text_color(rgb(colors.text)))
                .on_click(cx.listener(|s, _, _, cx| s.toggle_projects_section(cx)))
                .child(
                    row()
                        .gap(px(5.))
                        .items_center()
                        .child(
                            div()
                                .text_size(px(crate::theme::scaled_ui(12.)))
                                .font_weight(FontWeight::MEDIUM)
                                .child("Projects"),
                        )
                        .child(
                            icon(if projects_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(px(12.)),
                        ),
                )
                .child(
                    row()
                        .gap(px(2.))
                        .items_center()
                        .child(
                            div()
                                .id("toggle-all-projects")
                                .debug_selector(|| "toggle-all-projects".into())
                                .size(px(22.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(colors.corner(6.)))
                                .text_color(rgb(colors.quiet))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                .tooltip(move |w, cx| {
                                    Tooltip::new(if any_project_expanded {
                                        "Collapse all projects"
                                    } else {
                                        "Expand all projects"
                                    })
                                    .build(w, cx)
                                })
                                .child(icon(IconName::ChevronsUpDown).size(px(14.)))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    cx.stop_propagation();
                                    s.toggle_all_project_folders(cx);
                                })),
                        )
                        .child(
                            div()
                                .id("add-project")
                                .debug_selector(|| "add-project".into())
                                .size(px(22.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(colors.corner(6.)))
                                .text_color(rgb(colors.quiet))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                .tooltip(|w, cx| Tooltip::new("Add project · ⌘ O").build(w, cx))
                                .child(icon(Glyph::FolderPlus).size(px(14.)))
                                .on_click(cx.listener(|s, _, w, cx| {
                                    cx.stop_propagation();
                                    s.add_project(&AddProject, w, cx);
                                })),
                        ),
                );

        let mut projects_list = col().gap(px(2.));
        let mut projects_est_height = 0.0_f32;
        if projects_open || projects_closing {
        for (visible_index, proj_idx) in visible_projects.iter().copied().enumerate() {
            let p = &self.projects[proj_idx];
            let active_project = self.project == proj_idx;
            let path_project = p.path.is_some();
            let last = p.threads.iter().filter_map(|t| t.last_active()).max();
            let stale_proj = last.is_some_and(|at| now_ms - at > STALE_MS);
            let hue = match p.path.as_deref() {
                Some(path) if !stale_proj => project_hue(colors, path),
                None => colors.blue,
                _ => colors.muted,
            };

            let ordered = thread_order(&p.threads, self.settings.thread_sort, now);
            let matching_threads: Vec<usize> = ordered
                .into_iter()
                .map(|(_, ti)| ti)
                .filter(|&ti| {
                    let t = &p.threads[ti];
                    // Pinned threads appear exclusively in the Pinned section above.
                    if t.is_pinned() || !self.sidebar_filter.matches(t) {
                        return false;
                    }
                    if q.is_empty() {
                        return true;
                    }
                    let content_hit = active_project && hits.and_then(|h| h.get(t.id)).is_some();
                    content_hit || !search::find(&t.title, &q).is_empty()
                })
                .collect();

            let project_name_matches = !q.is_empty() && !search::find(&p.name, &q).is_empty();
            if (filter_active && matching_threads.is_empty())
                || (!q.is_empty() && matching_threads.is_empty() && !project_name_matches)
            {
                continue;
            }
            any_search_match = true;

            let project_id = p.id;
            let folder_open = if !q.is_empty() || filter_active {
                !matching_threads.is_empty()
            } else {
                self.expanded_projects.contains(&project_id)
            };
            let folder_closing = q.is_empty() && !filter_active && !folder_open && self.closing_projects.contains_key(&project_id);
            let render_nested = folder_open || folder_closing;

            let dash = self.drop_slot.filter(|_| cx.has_active_drag()).and_then(|(from, slot)| {
                let still = slot == from || slot == from + 1;
                match () {
                    _ if still || !path_project => None,
                    _ if slot == proj_idx => Some(false),
                    _ if slot == proj_idx + 1 && visible_index + 1 == visible_project_count => Some(true),
                    _ => None,
                }
            });

            let title_label = if path_project { p.name.clone() } else { "Chats".to_string() };
            let tip = match &p.path {
                Some(path) if p.folders.is_empty() => format!("{} · {}", p.name, tilde(path)),
                Some(path) => format!("{} · {} and {} more", p.name, tilde(path), p.folders.len()),
                None => "Chats · not tied to a project".to_string(),
            };
            let bounds_store = self.project_bounds.clone();
            let folder_icon: Icon = if path_project {
                if folder_open { IconName::FolderOpen.into() } else { IconName::Folder.into() }
            } else {
                Glyph::Message.into()
            };

            let folder_row = row()
                .id(("project", project_id))
                .debug_selector(move || format!("sidebar-project-{visible_index}"))
                .group("project")
                .relative()
                .h(px(34.))
                .mx(px(8.))
                .px(px(10.))
                .gap(px(10.))
                .items_center()
                .rounded(px(colors.corner(9.)))
                .cursor_pointer()
                .when(active_project, |s| s.bg(rgb(active_row_bg)))
                .when(!active_project, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                .child(
                    canvas(
                        move |bounds, _, _| {
                            bounds_store.borrow_mut().insert(project_id, bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(
                    folder_icon
                        .size(px(15.))
                        .flex_shrink_0()
                        .text_color(rgb(if active_project || folder_open { colors.text } else { colors.muted })),
                )
                .child(
                    one_line(title_label, 18.)
                        .flex_1()
                        .min_w_0()
                        .text_size(px(crate::theme::scaled_ui(13.)))
                        .font_weight(if active_project { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                        .text_color(rgb(if active_project || folder_open { colors.text } else { colors.muted })),
                )
                .child(
                    div()
                        .id(("project-new-thread", project_id))
                        .debug_selector(move || format!("project-new-thread-{visible_index}"))
                        .size(px(22.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(colors.corner(6.)))
                        .text_color(rgb(colors.quiet))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                        .tooltip(|w, cx| Tooltip::new("New thread in project").build(w, cx))
                        .child(icon(IconName::Plus).size(px(13.)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            s.new_thread_in_project(proj_idx, w, cx);
                        })),
                )
                .when(path_project, |s| {
                    s.child(
                        div()
                            .id(("project-more", project_id))
                            .debug_selector(move || format!("project-more-{visible_index}"))
                            .size(px(22.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(colors.corner(6.)))
                            .text_color(rgb(colors.quiet))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                            .tooltip(|w, cx| Tooltip::new("Project options").build(w, cx))
                            .child(icon(IconName::EllipsisVertical).size(px(13.)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |s, e: &ClickEvent, w, cx| {
                                cx.stop_propagation();
                                s.project_menu(proj_idx, e.position(), w, cx);
                            })),
                    )
                })
                .map(|s| match dash {
                    Some(below) => s.child(
                        div()
                            .absolute()
                            .left(px(12.))
                            .right(px(12.))
                            .when(below, |s| s.bottom(px(-2.)))
                            .when(!below, |s| s.top(px(-2.)))
                            .h(px(2.))
                            .rounded_full()
                            .bg(rgb(colors.blue)),
                    ),
                    None => s,
                })
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .on_click(cx.listener(move |s, _, _, cx| {
                    if s.project == proj_idx {
                        s.toggle_project_folder(proj_idx, cx);
                    } else {
                        s.select_project(proj_idx, cx);
                    }
                }))
                .on_drag_move(cx.listener(move |s, e: &DragMoveEvent<DraggedProject>, _, cx| {
                    if !e.bounds.contains(&e.event.position) {
                        return;
                    }
                    if !path_project {
                        if s.drop_slot.take().is_some() {
                            cx.notify();
                        }
                        return;
                    }
                    let below = e.event.position.y > e.bounds.center().y;
                    let slot = Some((e.drag(cx).index, proj_idx + below as usize));
                    if s.drop_slot != slot {
                        s.drop_slot = slot;
                        cx.notify();
                    }
                }))
                .when(path_project, |s| {
                    let dragged = DraggedProject { index: proj_idx, name: p.name.clone(), hue };
                    s.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, _, cx| {
                            if s.drop_slot.take().is_some() {
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_down(MouseButton::Right, cx.listener(move |s, e: &MouseDownEvent, window, cx| {
                        s.project_menu(proj_idx, e.position, window, cx);
                    }))
                    .on_drag(dragged, |d, _, _, cx| cx.new(|_| d.clone()))
                });

            let mut project_group = col().gap(px(1.)).child(folder_row);
            let mut group_est_height = 34.0_f32;

            if render_nested {
                let mut est_height = 35.;
                let mut nested = col()
                    .relative()
                    .ml(px(30.))
                    .mr(px(8.))
                    .py(px(2.))
                    .gap(px(1.));

                if matching_threads.is_empty() {
                    nested = nested.child(
                        div()
                            .px(px(8.))
                            .py(px(4.))
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .text_color(rgb(colors.quiet))
                            .child("No threads yet"),
                    );
                } else {
                    let has_overflow = q.is_empty() && !filter_active && matching_threads.len() > INITIAL_PROJECT_THREADS;
                    let show_all = !has_overflow || self.expanded_project_threads.contains(&project_id);
                    let more_closing = has_overflow
                        && !show_all
                        && self.closing_project_threads.contains_key(&project_id);

                    if !has_overflow {
                        let mut total_h = 0.;
                        for ti in matching_threads {
                            let (entry, row_h) = self.render_sidebar_thread_entry(
                                colors,
                                active_row_bg,
                                proj_idx,
                                ti,
                                false,
                                false,
                                now_ms,
                                hits,
                                cx,
                            );
                            total_h += row_h;
                            nested = nested.child(entry);
                        }
                        est_height = 4. + total_h - 1.;
                    } else {
                        let (top_indices, overflow_indices) = if show_all {
                            (
                                matching_threads[..INITIAL_PROJECT_THREADS].to_vec(),
                                matching_threads[INITIAL_PROJECT_THREADS..].to_vec(),
                            )
                        } else {
                            partition_project_threads(
                                &matching_threads,
                                active_project.then_some(self.thread),
                                false,
                            )
                        };

                        let mut top_h = 0.;
                        let mut top_group = col().relative().gap(px(1.));
                        let top_len = top_indices.len();
                        for (idx, ti) in top_indices.iter().copied().enumerate() {
                            let soft_tail = !show_all && idx + 1 == top_len;
                            let (entry, row_h) = self.render_sidebar_thread_entry(
                                colors,
                                active_row_bg,
                                proj_idx,
                                ti,
                                soft_tail,
                                false,
                                now_ms,
                                hits,
                                cx,
                            );
                            top_h += row_h;
                            top_group = top_group.child(entry);
                        }
                        if !show_all {
                            let last_top_active = active_project
                                && top_indices.last().copied() == Some(self.thread);
                            top_group = top_group.child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .bottom_0()
                                    .h(px(26.))
                                    .bg(linear_gradient(
                                        180.,
                                        linear_color_stop(
                                            Hsla::from(rgb(colors.chrome)).opacity(0.),
                                            0.,
                                        ),
                                        linear_color_stop(
                                            Hsla::from(rgb(colors.chrome)).opacity(
                                                if last_top_active {
                                                    0.28
                                                } else if colors.glass() {
                                                    // Over clear glass, a full fade reads as a band.
                                                    0.55
                                                } else {
                                                    0.84
                                                },
                                            ),
                                            1.,
                                        ),
                                    )),
                            );
                        }
                        nested = nested.child(top_group);

                        let mut overflow_h = 0.;
                        if (show_all || more_closing) && !overflow_indices.is_empty() {
                            let mut overflow_group = col().gap(px(1.));
                            for ti in overflow_indices {
                                let (entry, row_h) = self.render_sidebar_thread_entry(
                                    colors,
                                    active_row_bg,
                                    proj_idx,
                                    ti,
                                    false,
                                    false,
                                    now_ms,
                                    hits,
                                    cx,
                                );
                                overflow_h += row_h;
                                overflow_group = overflow_group.child(entry);
                            }
                            let overflow_el: AnyElement = if crate::motion::reduced() {
                                overflow_group.into_any_element()
                            } else {
                                let motion = if show_all {
                                    self.project_threads_motions.get(&project_id).copied()
                                } else {
                                    self.closing_project_threads
                                        .get(&project_id)
                                        .map(|&(m, _)| m)
                                };
                                let reveal = crate::motion::slide_height(
                                    ("project-more-threads", project_id),
                                    show_all,
                                    px((overflow_h - 1.).max(1.)),
                                    crate::motion::Surface::Accordion,
                                    overflow_group,
                                );
                                match motion {
                                    Some(m) => reveal.started_at(m.started_at()).into_any_element(),
                                    None => reveal.into_any_element(),
                                }
                            };
                            nested = nested.child(overflow_el);
                        }

                        let hidden_count = matching_threads.len() - INITIAL_PROJECT_THREADS;
                        let toggle_tip = if show_all {
                            "Collapse older threads".to_string()
                        } else {
                            format!(
                                "Show {hidden_count} more thread{}",
                                if hidden_count == 1 { "" } else { "s" }
                            )
                        };
                        let toggle_selector = format!("sidebar-show-more-{visible_index}");
                        nested = nested.child(
                            row()
                                .id(("project-show-more", proj_idx))
                                .debug_selector(move || toggle_selector.clone())
                                .h(px(27.))
                                .px(px(8.))
                                .items_center()
                                .rounded(px(colors.corner(7.)))
                                .cursor_pointer()
                                .text_size(px(crate::theme::scaled_ui(12.)))
                                .text_color(rgb(colors.quiet))
                                .hover(|s| {
                                    s.bg(Hsla::from(rgb(colors.hover)).opacity(0.65))
                                        .text_color(rgb(colors.text))
                                })
                                .active(|s| s.opacity(0.8))
                                .tooltip(move |w, cx| Tooltip::new(toggle_tip.clone()).build(w, cx))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.toggle_project_threads(proj_idx, cx);
                                }))
                                .child(if show_all { "Show less" } else { "Show more" }),
                        );

                        est_height = 4. + top_h + (if show_all { overflow_h } else { 0. }) + 28. - 1.;
                    }
                }
                let nested_element: AnyElement = if !q.is_empty() || crate::motion::reduced() {
                    nested.into_any_element()
                } else {
                    let motion = if folder_open {
                        self.folder_motions.get(&project_id).copied()
                    } else {
                        self.closing_projects.get(&project_id).map(|&(m, _)| m)
                    };
                    let reveal = crate::motion::slide_height(
                        ("folder-accordion", project_id),
                        folder_open,
                        px(est_height),
                        crate::motion::Surface::Accordion,
                        nested,
                    );
                    match motion {
                        Some(m) => reveal.started_at(m.started_at()).into_any_element(),
                        None => reveal.into_any_element(),
                    }
                };
                if folder_open {
                    group_est_height += 1. + est_height;
                }
                project_group = project_group.child(nested_element);
            }

            if projects_est_height > 0. {
                projects_est_height += 2.;
            }
            projects_est_height += group_est_height;
            projects_list = projects_list.child(project_group);
        }
        }

        let mut projects_tree = col().pb(px(4.)).gap(px(2.));
        if projects_open || projects_closing {
            let projects_el: AnyElement = if !q.is_empty() || crate::motion::reduced() {
                projects_list.into_any_element()
            } else {
                let motion = if projects_open {
                    self.projects_motion
                } else {
                    self.projects_closing.map(|(m, _)| m)
                };
                let reveal = crate::motion::slide_height(
                    ("projects-section-accordion", 0usize),
                    projects_open,
                    px(projects_est_height.max(1.)),
                    crate::motion::Surface::Accordion,
                    projects_list,
                );
                match motion {
                    Some(m) => reveal.started_at(m.started_at()).into_any_element(),
                    None => reveal.into_any_element(),
                }
            };
            projects_tree = projects_tree.child(projects_el);
        }

        if searching {
            projects_tree = projects_tree.child(
                row()
                    .h(px(30.))
                    .mx_2()
                    .px_2()
                    .gap_2()
                    .text_color(rgb(colors.muted))
                    .child(row().w(px(14.)).justify_center().child(spinner(colors)))
                    .child("Searching…"),
            );
        } else if !q.is_empty() && !any_search_match {
            projects_tree = projects_tree.child(div().px(px(14.)).py_2().text_color(rgb(colors.muted)).child("No matches"));
        } else if filter_active
            && self.sidebar_filter != SidebarThreadFilter::Pinned
            && !any_search_match
        {
            let empty_msg = match self.sidebar_filter {
                SidebarThreadFilter::Live => "No live threads",
                SidebarThreadFilter::Unread => "No unread threads",
                SidebarThreadFilter::Heavy => "No heavy threads",
                _ => "No matches",
            };
            projects_tree = projects_tree.child(
                div()
                    .px(px(14.))
                    .py_2()
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .text_color(rgb(colors.quiet))
                    .child(empty_msg),
            );
        }

        let projects_scroll_body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .on_drop(cx.listener(|s, d: &DraggedProject, window, cx| {
                s.drop_slot = None;
                let slot = s.project_drop_slot(window.mouse_position());
                if let Some(slot) = slot
                    .filter(|slot| d.index > 0 && *slot > 0 && *slot <= s.projects.len())
                {
                    s.move_project(d.index, if slot > d.index { slot - 1 } else { slot }, cx);
                } else {
                    cx.notify();
                }
            }))
            .child(
                div()
                    .id("sidebar-project-scroll")
                    .debug_selector(|| "sidebar-project-list".into())
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.project_scroll)
                    .child(projects_tree),
            )
            .slim_vertical_scrollbar(&self.project_scroll);

        let sidebar_body = col()
            .size_full()
            .child(self.render_sidebar_filter_pills(colors, cx))
            .child(pinned_section)
            .child(projects_header)
            .child(projects_scroll_body);

        col()
            .size_full()
            .id("unified-sidebar")
            .debug_selector(|| "unified-sidebar".into())
            .bg(colors.shell_bg())
            .border_r_1()
            .border_color(rgb(colors.border))
            .overflow_hidden()
            .child(self.sidebar_mini_activity(colors, cx))
            .child(div().flex_1().min_h_0().child(sidebar_body))
            .child(
                row()
                    .id("open-prefs")
                    .debug_selector(|| "open-prefs".into())
                    .flex_shrink_0()
                    .h(px(36.))
                    .px(px(12.))
                    .gap(px(8.))
                    .items_center()
                    .border_t_1()
                    .border_color(rgb(colors.row_border))
                    .text_color(rgb(colors.muted))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .on_click(cx.listener(|s, e: &ClickEvent, w, cx| {
                        s.open_prefs_from_click(!e.is_keyboard(), w, cx)
                    }))
                    .child(icon(IconName::Settings).size(px(14.)))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .child("Settings"),
                    )
                    .child(
                        div()
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .text_color(rgb(colors.quiet))
                            .child("⌘ ,"),
                    ),
            )
            .into_any_element()
    }

}

#[cfg(test)]
mod thread_order_tests {
    use super::{Day, short_age, thread_order};
    use crate::model::{Block, Message, Thread};
    use crate::settings::ThreadSort;
    use chrono::TimeZone;

    fn thread(id: usize, sent: &[i64]) -> Thread {
        let mut t = Thread::new(id, 0);
        for at in sent {
            t.blocks.push(Block::User(Message { text: "hi".into(), at: Some(*at) }));
            t.mark_active(*at);
        }
        t
    }

    #[test]
    fn sorts_newest_first_and_sections_by_day() {
        let now = chrono::Local.with_ymd_and_hms(2026, 11, 21, 15, 0, 0).unwrap();
        let at = |d: u32, h: u32| chrono::Local.with_ymd_and_hms(2026, 11, d, h, 0, 0).unwrap().timestamp_millis();
        let threads = vec![
            thread(1, &[at(10, 9), at(21, 8)]), // began long ago, active this morning
            thread(2, &[at(20, 23)]),           // yesterday, late
            thread(3, &[at(21, 10)]),           // began this morning, after 1 was active
            Thread::new(4, 0),                  // empty: just made
            {
                // From before times were kept.
                let mut t = Thread::new(5, 0);
                t.blocks.push(Block::User(Message { text: "old".into(), at: None }));
                t
            },
        ];
        let ids = |sort| thread_order(&threads, sort, now).into_iter().map(|(d, i)| (d, threads[i].id)).collect::<Vec<_>>();
        assert_eq!(
            ids(ThreadSort::LastActive),
            [(Day::Today, 4), (Day::Today, 3), (Day::Today, 1), (Day::Yesterday, 2), (Day::Older, 5)]
        );
        assert_eq!(
            ids(ThreadSort::Created),
            [(Day::Today, 4), (Day::Today, 3), (Day::Yesterday, 2), (Day::Older, 1), (Day::Older, 5)]
        );
    }

    #[test]
    fn short_age_changes_units_at_each_boundary() {
        let now = 10 * 7 * 24 * 60 * 60 * 1000_i64;
        assert_eq!(short_age(now, now), "now");
        assert_eq!(short_age(now - 59_999, now), "now");
        assert_eq!(short_age(now - 60_000, now), "1m");
        assert_eq!(short_age(now - 59 * 60_000, now), "59m");
        assert_eq!(short_age(now - 60 * 60_000, now), "1h");
        assert_eq!(short_age(now - 24 * 60 * 60_000, now), "1d");
        assert_eq!(short_age(now - 7 * 24 * 60 * 60_000, now), "1w");
        assert_eq!(short_age(now + 1, now), "now");
    }

    #[test]
    fn activity_helpers_format_elapsed() {
        assert_eq!(super::format_elapsed(-100), "0:00");
        assert_eq!(super::format_elapsed(4_200), "0:04");
        assert_eq!(super::format_elapsed(83_000), "1:23");
        assert_eq!(super::format_elapsed(3_720_000), "1h02m");
    }

    #[test]
    fn partition_project_threads_caps_at_five_and_keeps_older_active_thread_visible() {
        use super::partition_project_threads;

        assert_eq!(
            partition_project_threads(&[0, 1, 2, 3, 4], Some(2), false),
            (vec![0, 1, 2, 3, 4], vec![])
        );
        assert_eq!(
            partition_project_threads(&[0, 1, 2, 3, 4, 5, 6, 7], Some(0), false),
            (vec![0, 1, 2, 3, 4], vec![5, 6, 7])
        );
        assert_eq!(
            partition_project_threads(&[0, 1, 2, 3, 4, 5, 6, 7], Some(6), false),
            (vec![0, 1, 2, 3, 6], vec![4, 5, 7])
        );
        assert_eq!(
            partition_project_threads(&[0, 1, 2, 3, 4, 5, 6], Some(6), true),
            (vec![0, 1, 2, 3, 4, 5, 6], vec![])
        );
    }

    #[test]
    fn sidebar_thread_filter_matches_all_pinned_and_heavy() {
        use super::SidebarThreadFilter;
        use crate::model::ContextAuditSnapshot;

        let mut normal = Thread::new(1, 0);
        normal.latest_audit = Some(ContextAuditSnapshot {
            used_tokens: 40_000,
            window_size: 200_000,
            ..Default::default()
        });

        let mut pinned = Thread::new(2, 0);
        pinned.pinned_at = Some(1_000);

        let mut heavy_by_tokens = Thread::new(3, 0);
        heavy_by_tokens.latest_audit = Some(ContextAuditSnapshot {
            used_tokens: 150_000,
            window_size: 0,
            ..Default::default()
        });

        let mut heavy_by_ratio = Thread::new(4, 0);
        heavy_by_ratio.latest_audit = Some(ContextAuditSnapshot {
            used_tokens: 65_000,
            window_size: 100_000,
            ..Default::default()
        });

        let mut just_under_ratio = Thread::new(5, 0);
        just_under_ratio.latest_audit = Some(ContextAuditSnapshot {
            used_tokens: 64_999,
            window_size: 100_000,
            ..Default::default()
        });

        let no_audit = Thread::new(6, 0);

        let mut live = Thread::new(7, 0);
        live.state = crate::model::ThreadState::Running;

        let mut waiting = Thread::new(8, 0);
        waiting.state = crate::model::ThreadState::Waiting;

        let mut unread = Thread::new(9, 0);
        unread.unread = true;

        for t in [&normal, &pinned, &heavy_by_tokens, &heavy_by_ratio, &just_under_ratio, &no_audit, &live, &waiting, &unread] {
            assert!(SidebarThreadFilter::All.matches(t));
        }

        assert!(!SidebarThreadFilter::Live.matches(&normal));
        assert!(SidebarThreadFilter::Live.matches(&live));
        assert!(SidebarThreadFilter::Live.matches(&waiting));

        assert!(!SidebarThreadFilter::Unread.matches(&normal));
        assert!(SidebarThreadFilter::Unread.matches(&unread));

        assert!(!SidebarThreadFilter::Pinned.matches(&normal));
        assert!(SidebarThreadFilter::Pinned.matches(&pinned));

        assert!(!SidebarThreadFilter::Heavy.matches(&normal));
        assert!(!SidebarThreadFilter::Heavy.matches(&pinned));
        assert!(SidebarThreadFilter::Heavy.matches(&heavy_by_tokens));
        assert!(SidebarThreadFilter::Heavy.matches(&heavy_by_ratio));
        assert!(!SidebarThreadFilter::Heavy.matches(&just_under_ratio));
        assert!(!SidebarThreadFilter::Heavy.matches(&no_audit));
    }

    #[test]
    fn token_badge_formats_heavy_counts_only() {
        use super::format_token_badge;

        assert_eq!(format_token_badge(0), None);
        assert_eq!(format_token_badge(149_999), None);
        assert_eq!(format_token_badge(150_000), Some("150k".into()));
        assert_eq!(format_token_badge(240_000), Some("240k".into()));
        assert_eq!(format_token_badge(240_500), Some("241k".into()));
        assert_eq!(format_token_badge(1_250_000), Some("1.2M".into()));
    }

    #[test]
    fn shortcut_hints_cover_all_focus_areas_and_composer_states() {
        use super::super::chrome::{FocusArea, permission_shortcut_hints, shortcut_hints};
        use crate::model::WorkMode;

        let build_idle = shortcut_hints(FocusArea::Composer, WorkMode::Build, false, false);
        let plan_idle = shortcut_hints(FocusArea::Composer, WorkMode::Plan, false, false);
        assert!(build_idle.contains("Tab") && build_idle.contains("! Shell"));
        assert!(plan_idle.contains("Plan") && plan_idle.contains("Tab Build"));
        assert_ne!(build_idle, plan_idle);

        let running_steer = shortcut_hints(FocusArea::Composer, WorkMode::Build, true, true);
        let running_interrupt = shortcut_hints(FocusArea::Composer, WorkMode::Build, true, false);
        assert!(running_steer.contains("Steer") && running_steer.contains("Esc Interrupt"));
        assert!(running_interrupt.contains("Interrupt") && running_interrupt.contains("Queue"));

        let shell = shortcut_hints(FocusArea::ShellComposer, WorkMode::Build, false, false);
        assert!(shell.contains("Run command"));

        assert!(shortcut_hints(FocusArea::PermissionPrompt, WorkMode::Build, true, false).contains("Allow all"));
        assert!(permission_shortcut_hints(true).contains("Enter Allow"));
        assert!(!permission_shortcut_hints(true).contains("Allow all"));
        assert!(permission_shortcut_hints(false).contains("Y Allow · A Allow all"));
        assert!(shortcut_hints(FocusArea::AskPrompt, WorkMode::Build, true, false).contains("Skip"));
        assert!(shortcut_hints(FocusArea::CommandMenu, WorkMode::Build, false, false).contains("Select"));
        assert!(shortcut_hints(FocusArea::MentionMenu, WorkMode::Build, false, false).contains("Select"));
        assert!(shortcut_hints(FocusArea::Terminal, WorkMode::Build, false, false).contains("Shell"));
        assert!(shortcut_hints(FocusArea::DiffOrFileTab, WorkMode::Build, false, false).contains("Attach selection"));
        assert!(shortcut_hints(FocusArea::GitPanel, WorkMode::Build, false, false).contains("Stage"));
        assert!(shortcut_hints(FocusArea::Sidebar, WorkMode::Build, false, false).contains("New thread"));
        assert!(shortcut_hints(FocusArea::Transcript, WorkMode::Build, false, false).contains("Revert/Fork"));
        assert!(shortcut_hints(FocusArea::Launcher, WorkMode::Build, false, false).contains("Filter"));
        assert!(shortcut_hints(FocusArea::Preferences, WorkMode::Build, false, false).contains("Search"));
    }
}
