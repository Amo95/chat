//! The right panel: agent context, Git changes, and the project's files.
use super::ui::*;
use super::*;
use crate::{
    agent::Step,
    icons::Glyph,
    model::{ContextAudit, DepletionKind, ThreadAnalytics, TimelinePoint},
    settings::SkillProfile,
};
use gpui_component::{Icon, IconName, tooltip::Tooltip};

fn side_glyph(side: Side) -> Icon {
    match side {
        Side::Context => IconName::Asterisk.into(),
        Side::Changes => Glyph::Branch.into(),
        Side::Files => Glyph::Files.into(),
        Side::Budget => Glyph::Gauge.into(),
        Side::Skills => Glyph::Sparkle.into(),
        Side::Companions => Glyph::Link.into(),
    }
}

fn depletion_color(colors: Palette, kind: DepletionKind) -> u32 {
    match kind {
        DepletionKind::System => colors.quiet,
        DepletionKind::Instruction => colors.amber,
        DepletionKind::Skill => colors.green,
        DepletionKind::ToolRead | DepletionKind::ToolEdit | DepletionKind::ToolSearch => colors.blue,
        DepletionKind::ToolRun => colors.orange,
        DepletionKind::Conversation => colors.lane(1),
    }
}

/// A change's status letter as shown, and its colour.
fn change_mark(colors: Palette, status: u8) -> (char, u32) {
    match status {
        b'?' => ('U', colors.green),
        b'A' => ('A', colors.green),
        b'D' => ('D', colors.red),
        b'U' => ('!', colors.red),
        b'R' | b'C' => ('R', colors.blue),
        _ => ('M', colors.amber),
    }
}

/// Which change a folder shows when it holds several: conflicts first, then
/// edits, then new files.
fn weight(status: u8) -> u8 {
    match status {
        b'U' => 3,
        b'?' | b'A' => 1,
        _ => 2,
    }
}

/// "$0.42", or the amount and currency code for anything but dollars.
fn money(amount: f64, currency: &str) -> String {
    match currency {
        "USD" | "usd" | "$" => format!("${amount:.2} spent"),
        code => format!("{amount:.2} {code} spent"),
    }
}

/// "84.2k" for token counts.
fn tokens(n: u64) -> String {
    if n >= 1000 { format!("{:.1}k", n as f64 / 1000.) } else { n.to_string() }
}

/// Compact uppercase token label for KPI cards, chart axes, and spike deltas:
/// "199K", "73.0K", "8.28K", "420".
fn compact_tokens(n: u64) -> String {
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

pub(super) fn compact_tokens_label(n: u64) -> String {
    compact_tokens(n)
}

fn compact_duration(ms: u64) -> String {
    if ms >= 60_000 {
        format!("{:.1}m", ms as f64 / 60_000.)
    } else if ms >= 1_000 {
        format!("{:.1}s", ms as f64 / 1_000.)
    } else {
        format!("{ms}ms")
    }
}

struct CachedIndexEntry {
    head_sha: Option<String>,
    docs_mtime: Option<std::time::SystemTime>,
    report: crate::codebase_index::IndexReport,
}

static CODEBASE_INDEX_UI_CACHE: std::sync::OnceLock<
    std::sync::Mutex<HashMap<PathBuf, CachedIndexEntry>>,
> = std::sync::OnceLock::new();
static CODEBASE_INDEX_IN_FLIGHT: std::sync::OnceLock<std::sync::Mutex<HashSet<PathBuf>>> =
    std::sync::OnceLock::new();

pub(super) fn invalidate_codebase_index_ui_cache(root: &Path) {
    if let Some(cache) = CODEBASE_INDEX_UI_CACHE.get() {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(root);
    }
}

fn docs_dir_mtime(root: &Path) -> Option<std::time::SystemTime> {
    let docs_dir = root.join(".codebase-indexer").join("docs");
    let mut latest = std::fs::metadata(&docs_dir).ok().and_then(|m| m.modified().ok());
    if let Ok(entries) = std::fs::read_dir(&docs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("md")
                && let Ok(mtime) = entry.metadata().and_then(|m| m.modified())
            {
                latest = Some(latest.map_or(mtime, |prev| prev.max(mtime)));
            }
        }
    }
    latest
}

impl Workspace {
    fn open_codebase_reindex_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.entity().downgrade();
        let build: popover::Builder = Rc::new(move |_| {
            let background = weak.clone();
            let current = weak.clone();
            let fresh = weak.clone();
            vec![
                crate::menu::Entry::Item(crate::menu::Item::new("In background").on_click(
                    move |_, cx| {
                        let _ = background.update(cx, |s, cx| {
                            s.index_primary_docs_headless(true, cx);
                        });
                    },
                )),
                crate::menu::Entry::Item(crate::menu::Item::new("In current session").on_click(
                    move |window, cx| {
                        let _ = current.update(cx, |s, cx| {
                            s.update_codebase_index_in_current_session(window, cx);
                        });
                    },
                )),
                crate::menu::Entry::Item(crate::menu::Item::new("In new thread").on_click(
                    move |window, cx| {
                        let _ = fresh.update(cx, |s, cx| {
                            s.update_codebase_index(window, cx);
                        });
                    },
                )),
            ]
        });
        self.open_popover(true, "codebase-reindex-menu", position, Corner::TopRight, 190., None, build, window, cx);
    }

    pub(super) fn codebase_index_row(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.codebase_indexer_on() {
            return None;
        }
        let root = self.current_project().path.as_deref()?;
        let indexing_docs = crate::companion::is_indexing_docs(root);
        let head_sha = crate::context_pack::read_head_sha(root);
        let docs_mtime = docs_dir_mtime(root);

        let cached_report = {
            let cache = CODEBASE_INDEX_UI_CACHE
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.get(root).and_then(|entry| {
                (entry.head_sha == head_sha && entry.docs_mtime == docs_mtime)
                    .then(|| entry.report.clone())
            })
        };

        let report = match cached_report {
            Some(report) => report,
            None => {
                let root_buf = root.to_path_buf();
                let should_spawn = {
                    let mut in_flight = CODEBASE_INDEX_IN_FLIGHT
                        .get_or_init(Default::default)
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    in_flight.insert(root_buf.clone())
                };
                if should_spawn {
                    cx.spawn(async move |this, cx| {
                        let (root_done, report, sha, mtime) = cx
                            .background_executor()
                            .spawn(async move {
                                let sha = crate::context_pack::read_head_sha(&root_buf);
                                let mtime = docs_dir_mtime(&root_buf);
                                let rep = crate::codebase_index::cached_evaluate_project_sync(&root_buf);
                                (root_buf, rep, sha, mtime)
                            })
                            .await;
                        {
                            let mut cache = CODEBASE_INDEX_UI_CACHE
                                .get_or_init(Default::default)
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            cache.insert(
                                root_done.clone(),
                                CachedIndexEntry {
                                    head_sha: sha,
                                    docs_mtime: mtime,
                                    report,
                                },
                            );
                        }
                        {
                            let mut in_flight = CODEBASE_INDEX_IN_FLIGHT
                                .get_or_init(Default::default)
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            in_flight.remove(&root_done);
                        }
                        let _ = this.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                }
                if !indexing_docs {
                    return None;
                }
                let colors = palette(cx);
                let card_bg = blend(colors.background, colors.panel, 0.45);
                return Some(
                    col().px_3().pt_2().pb_1().child(
                        row()
                            .id("codebase-index-status")
                            .px(px(10.))
                            .py(px(7.))
                            .gap(px(6.))
                            .items_center()
                            .justify_between()
                            .rounded(px(colors.corner(8.)))
                            .bg(rgb(card_bg))
                            .border_1()
                            .border_color(rgb(colors.row_border))
                            .child(
                                row()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        div()
                                            .size(px(6.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(rgb(colors.amber)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(crate::theme::scaled_ui(10.5)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text))
                                            .child("Indexing codebase…"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("codebase-index-action")
                                    .flex_shrink_0()
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(px(colors.corner(5.)))
                                    .bg(rgb(colors.amber_tint))
                                    .border_1()
                                    .border_color(Hsla::from(rgb(colors.amber)).opacity(0.24))
                                    .text_size(px(crate::theme::scaled_ui(10.)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.amber))
                                    .child("Indexing…"),
                            ),
                    ),
                );
            }
        };
        let colors = palette(cx);
        let card_bg = blend(colors.background, colors.panel, 0.45);

        let drift_pct = report.drift_pct;
        let threshold = report.reindex_threshold;
        let changed_count = report.changed_files;

        let body = match report.verdict {
            crate::codebase_index::IndexVerdict::Skip => return None,
            crate::codebase_index::IndexVerdict::Fresh { docs_count } => {
                let warming = drift_pct >= 55;
                let bar_color = if indexing_docs || warming {
                    colors.amber
                } else {
                    colors.green
                };
                let tip = if indexing_docs {
                    "Updating codebase index docs in background…".to_string()
                } else if changed_count == 0 {
                    format!(
                        "{docs_count} index docs fresh (0/{threshold} files changed) · reaches 100% when re-index is needed"
                    )
                } else {
                    format!(
                        "{changed_count} of {threshold} source files changed ({drift_pct}% drift) · agent verifies changed files on disk; re-index needed at 100%"
                    )
                };
                let fill_ratio = (drift_pct as f32 / 100.).clamp(0., 1.);
                let action_pill = if indexing_docs {
                    div()
                        .id("codebase-index-fresh-action")
                        .debug_selector(|| "codebase-index-fresh-action".into())
                        .flex_shrink_0()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(colors.corner(5.)))
                        .bg(rgb(colors.amber_tint))
                        .border_1()
                        .border_color(Hsla::from(rgb(colors.amber)).opacity(0.24))
                        .text_size(px(crate::theme::scaled_ui(10.)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.amber))
                        .child("Indexing…")
                } else {
                    div()
                        .id("codebase-index-fresh-action")
                        .debug_selector(|| "codebase-index-fresh-action".into())
                        .flex_shrink_0()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(colors.corner(5.)))
                        .cursor_pointer()
                        .bg(rgb(colors.panel))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .text_size(px(crate::theme::scaled_ui(10.)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.muted))
                        .hover(|h| h.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                        .on_click(cx.listener(|s, ev: &ClickEvent, window, cx| {
                            s.open_codebase_reindex_menu(ev.position(), window, cx);
                        }))
                        .child("Re-index")
                };
                col()
                    .id("codebase-index-status")
                    .debug_selector(|| "codebase-index-fresh".into())
                    .px(px(10.))
                    .py(px(7.))
                    .gap(px(5.))
                    .rounded(px(colors.corner(8.)))
                    .bg(rgb(card_bg))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .child(
                        row()
                            .w_full()
                            .gap(px(6.))
                            .items_center()
                            .child(
                                div()
                                    .size(px(6.))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(rgb(bar_color)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(crate::theme::scaled_ui(10.5)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.text))
                                    .child(if indexing_docs {
                                        "Indexing codebase…".to_string()
                                    } else {
                                        format!("Codebase indexed · {docs_count} docs")
                                    }),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(mono())
                                    .text_size(px(crate::theme::scaled_ui(10.)))
                                    .text_color(rgb(if warming { colors.amber } else { colors.muted }))
                                    .child(format!("{drift_pct}%")),
                            )
                            .child(action_pill),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(4.))
                            .rounded_full()
                            .bg(rgb(colors.hover))
                            .overflow_hidden()
                            .when(fill_ratio > 0., |track| {
                                track.child(
                                    div()
                                        .h_full()
                                        .w(relative(fill_ratio))
                                        .rounded_full()
                                        .bg(rgb(bar_color)),
                                )
                            }),
                    )
            }
            crate::codebase_index::IndexVerdict::Stale {
                docs_count,
                changed_files,
            } => {
                let tip = if indexing_docs {
                    "Updating codebase index docs in background…".to_string()
                } else {
                    format!(
                        "{changed_files} source files changed (100% of {threshold}-file drift budget) · {docs_count} stale docs paused until re-indexed to prevent hallucinations"
                    )
                };
                let action_pill = if indexing_docs {
                    div()
                        .id("codebase-index-action")
                        .debug_selector(|| "codebase-index-action".into())
                        .flex_shrink_0()
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(colors.corner(5.)))
                        .bg(rgb(colors.amber_tint))
                        .border_1()
                        .border_color(Hsla::from(rgb(colors.amber)).opacity(0.24))
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.amber))
                        .child("Indexing…")
                } else {
                    div()
                        .id("codebase-index-action")
                        .debug_selector(|| "codebase-index-action".into())
                        .flex_shrink_0()
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(colors.corner(5.)))
                        .cursor_pointer()
                        .bg(rgb(colors.panel))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.amber))
                        .hover(|h| h.bg(rgb(colors.hover)))
                        .on_click(cx.listener(|s, ev: &ClickEvent, window, cx| {
                            s.open_codebase_reindex_menu(ev.position(), window, cx);
                        }))
                        .child("Re-index")
                };
                col()
                    .id("codebase-index-status")
                    .debug_selector(|| "codebase-index-stale".into())
                    .px(px(10.))
                    .py(px(7.))
                    .gap(px(6.))
                    .rounded(px(colors.corner(8.)))
                    .bg(rgb(colors.amber_tint))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .child(
                        row()
                            .w_full()
                            .gap(px(6.))
                            .items_center()
                            .justify_between()
                            .child(
                                row()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        div()
                                            .size(px(6.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(rgb(colors.amber)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(crate::theme::scaled_ui(10.5)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.amber))
                                            .child(if indexing_docs {
                                                "Indexing codebase…"
                                            } else {
                                                "Needs re-index · 100%"
                                            }),
                                    ),
                            )
                            .child(action_pill),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(4.))
                            .rounded_full()
                            .bg(rgb(colors.hover))
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w_full()
                                    .rounded_full()
                                    .bg(rgb(colors.amber)),
                            ),
                    )
            }
            crate::codebase_index::IndexVerdict::Eligible { supplement } => {
                let files = report.stats.source_files;
                let files_label = if indexing_docs {
                    "Indexing codebase…".to_string()
                } else if files == 1 {
                    "1 source file".to_string()
                } else {
                    format!("{files} source files")
                };
                let btn_label = if indexing_docs {
                    "Indexing…"
                } else if supplement {
                    "Supplement Index"
                } else {
                    "Index Codebase"
                };
                let action_btn = if indexing_docs {
                    div()
                        .id("codebase-index-action")
                        .debug_selector(|| "codebase-index-action".into())
                        .flex_shrink_0()
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(colors.corner(5.)))
                        .bg(rgb(colors.amber_tint))
                        .border_1()
                        .border_color(Hsla::from(rgb(colors.amber)).opacity(0.24))
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.amber))
                        .tooltip(|w, cx| {
                            Tooltip::new("Generating codebase index docs in background…")
                                .build(w, cx)
                        })
                        .child(btn_label)
                } else {
                    div()
                        .id("codebase-index-action")
                        .debug_selector(|| "codebase-index-action".into())
                        .flex_shrink_0()
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(colors.corner(5.)))
                        .cursor_pointer()
                        .bg(rgb(colors.hover))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.text))
                        .hover(|h| h.bg(rgb(colors.selected)))
                        .tooltip(|w, cx| {
                            Tooltip::new("Generate index docs in background (zero foreground tokens)")
                                .build(w, cx)
                        })
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.index_primary_docs_headless(false, cx);
                        }))
                        .child(btn_label)
                };
                row()
                    .id("codebase-index-status")
                    .debug_selector(|| "codebase-index-eligible".into())
                    .px(px(9.))
                    .py(px(6.))
                    .gap(px(6.))
                    .items_center()
                    .justify_between()
                    .rounded(px(colors.corner(8.)))
                    .bg(rgb(card_bg))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .gap(px(6.))
                            .items_center()
                            .child(
                                icon(Glyph::FileCode)
                                    .size(px(12.))
                                    .text_color(rgb(if indexing_docs {
                                        colors.amber
                                    } else {
                                        colors.muted
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(crate::theme::scaled_ui(10.5)))
                                    .text_color(rgb(if indexing_docs {
                                        colors.text
                                    } else {
                                        colors.muted
                                    }))
                                    .child(files_label),
                            ),
                    )
                    .child(action_btn)
            }
        };

        Some(col().px_3().pt_2().pb_1().child(body))
    }

    fn toggle_skill_for_future(&mut self, path: &Path, disabled: bool, cx: &mut Context<Self>) {
        self.reset_skill_measurement();
        if let Err(error) = self.set_skill_disabled_for_future(path, disabled, cx)
            && let Some(thread) = self.current_thread_mut()
        {
            thread.notice(error);
        }
        cx.notify();
    }

    fn apply_skill_profile_preset(&mut self, profile: SkillProfile, cx: &mut Context<Self>) {
        let Some(project_path) = self.current_project().path.clone() else {
            return;
        };
        let agent_name = self
            .current_thread()
            .and_then(|t| self.settings.agents.get(t.agent))
            .map_or("", |a| a.name.as_str())
            .to_string();
        let available: Vec<(PathBuf, String, String)> = self
            .skills
            .get(&Some(project_path.clone()))
            .into_iter()
            .flatten()
            .filter(|s| crate::model::scope_matches_agent(s.scope, &agent_name))
            .map(|s| (s.path.clone(), s.name.clone(), s.description.clone()))
            .collect();

        self.reset_skill_measurement();
        let before_settings = self.settings.project_disabled_skills.clone();
        self.settings
            .apply_skill_profile(&project_path, &available, profile);
        let updated_disabled = self.settings.disabled_skills_for(&project_path);
        let before_thread = self
            .current_thread()
            .filter(|t| t.is_blank())
            .map(|t| t.disabled_skills.clone());
        if let Some(thread) = self.current_thread_mut()
            && thread.is_blank()
        {
            thread.disabled_skills = updated_disabled;
        }
        if let Err(error) = self.settings.save() {
            self.settings.project_disabled_skills = before_settings;
            if let Some(prev) = before_thread
                && let Some(thread) = self.current_thread_mut()
            {
                thread.disabled_skills = prev;
            }
            if let Some(thread) = self.current_thread_mut() {
                thread.notice(format!("Couldn't save the skill profile: {error}"));
            }
        }
        cx.notify();
    }
}

fn paint_timeline(b: Bounds<Pixels>, points: &[TimelinePoint], max_val: u64, colors: Palette, window: &mut Window) {
    let w = f32::from(b.size.width).max(1.);
    let h = f32::from(b.size.height).max(1.);
    let pad_top = 4.;
    let pad_bottom = 4.;
    let pad_right = 4.;
    let plot_w = (w - pad_right).max(1.);
    let plot_h = (h - pad_top - pad_bottom).max(1.);
    let max_f = max_val.max(1) as f32;
    let y_of = |v: u64| b.top() + px(pad_top + (1. - (v as f32 / max_f).clamp(0., 1.)) * plot_h);
    let y_base = y_of(0);

    let stroke_pts = |window: &mut Window, pts: &[Point<Pixels>], width: f32, color: Hsla| {
        if pts.len() < 2 {
            return;
        }
        let mut path = PathBuilder::stroke(px(width));
        path.move_to(pts[0]);
        for &pt in &pts[1..] {
            path.line_to(pt);
        }
        if let Ok(built) = path.build() {
            window.paint_path(built, color);
        }
    };
    let fill_under = |window: &mut Window, pts: &[Point<Pixels>], color: Hsla| {
        let (Some(&first), Some(&last)) = (pts.first(), pts.last()) else {
            return;
        };
        if pts.len() < 2 {
            return;
        }
        let mut area = PathBuilder::fill();
        area.move_to(point(first.x, y_base));
        for &pt in pts {
            area.line_to(pt);
        }
        area.line_to(point(last.x, y_base));
        area.close();
        if let Ok(built) = area.build() {
            window.paint_path(built, color);
        }
    };

    // Three subtle horizontal reference gridlines (top, middle, baseline).
    let grid_color = Hsla::from(rgb(colors.row_border)).opacity(0.7);
    for frac in [0., 0.5, 1.] {
        let gy = b.top() + px(pad_top + frac * plot_h);
        stroke_pts(window, &[point(b.left(), gy), point(b.left() + px(plot_w), gy)], 1., grid_color);
    }

    if points.is_empty() {
        return;
    }

    let (total_pts, cached_pts): (Vec<Point<Pixels>>, Vec<Point<Pixels>>) = if points.len() == 1 {
        let pt = &points[0];
        let yt = y_of(pt.total);
        let yc = y_of(pt.cached);
        (
            vec![point(b.left(), yt), point(b.left() + px(plot_w), yt)],
            vec![point(b.left(), yc), point(b.left() + px(plot_w), yc)],
        )
    } else {
        let denom = (points.len() - 1) as f32;
        let x_of = |i: usize| b.left() + px((i as f32 / denom) * plot_w);
        (
            points.iter().enumerate().map(|(i, p)| point(x_of(i), y_of(p.total))).collect(),
            points.iter().enumerate().map(|(i, p)| point(x_of(i), y_of(p.cached))).collect(),
        )
    };

    let has_cache = points.iter().any(|p| p.cached > 0);
    if has_cache {
        fill_under(window, &total_pts, Hsla::from(rgb(colors.green)).opacity(0.07));
        fill_under(window, &cached_pts, Hsla::from(rgb(colors.blue)).opacity(0.22));
        stroke_pts(window, &cached_pts, 1.4, Hsla::from(rgb(colors.blue)).opacity(0.88));
        stroke_pts(window, &total_pts, 1.6, Hsla::from(rgb(colors.green)));
    } else {
        fill_under(window, &total_pts, Hsla::from(rgb(colors.blue)).opacity(0.20));
        stroke_pts(window, &total_pts, 1.6, Hsla::from(rgb(colors.blue)));
    }

    // Highlight dot at the latest point.
    if let Some(&last) = total_pts.last() {
        let dot_color = if has_cache { colors.green } else { colors.blue };
        window.paint_quad(
            fill(
                Bounds::new(point(last.x - px(4.5), last.y - px(4.5)), size(px(9.), px(9.))),
                Hsla::from(rgb(dot_color)).opacity(0.28),
            )
            .corner_radii(px(4.5)),
        );
        window.paint_quad(
            fill(
                Bounds::new(point(last.x - px(2.5), last.y - px(2.5)), size(px(5.), px(5.))),
                rgb(dot_color),
            )
            .corner_radii(px(2.5)),
        );
    }
}

fn context_analytics_card(colors: Palette, a: &ThreadAnalytics) -> Div {
    let card_bg = blend(colors.background, colors.panel, 0.45);
    let label_size = px(crate::theme::scaled_ui(10.5));
    let sub_size = px(crate::theme::scaled_ui(10.5));
    let value_size = px(crate::theme::scaled_ui(15.));

    // 1. 3-column KPI strip: Cache Hit | Output | Activity
    let cache_cell = col()
        .flex_1()
        .min_w_0()
        .px(px(9.))
        .py(px(8.))
        .gap(px(2.))
        .child(div().text_size(label_size).text_color(rgb(colors.muted)).truncate().child("Cache Hit"))
        .child(match a.cache_hit_pct {
            Some(pct) => row()
                .items_baseline()
                .child(div().text_size(value_size).line_height(relative(1.15)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(colors.text)).child(format!("{pct:.1}")))
                .child(div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.muted)).child("%")),
            None => row().items_baseline().child(div().text_size(value_size).line_height(relative(1.15)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(colors.quiet)).child("—")),
        })
        .child(div().text_size(sub_size).text_color(rgb(colors.quiet)).truncate().child(if a.cache_hit_pct.is_some() { "last turn" } else { "no cache" }));

    let output_cell = col()
        .flex_1()
        .min_w_0()
        .px(px(9.))
        .py(px(8.))
        .gap(px(2.))
        .border_l_1()
        .border_color(rgb(colors.row_border))
        .child(div().text_size(label_size).text_color(rgb(colors.muted)).truncate().child("Output"))
        .child(
            div()
                .text_size(value_size)
                .line_height(relative(1.15))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(if a.has_token_breakdown { colors.text } else { colors.quiet }))
                .truncate()
                .child(if a.has_token_breakdown { compact_tokens(a.output_tokens) } else { "—".into() }),
        )
        .child(div().text_size(sub_size).text_color(rgb(colors.quiet)).truncate().child("total tokens"));

    let tools_word = if a.tool_count == 1 { "tool" } else { "tools" };
    let activity_sub = match a.avg_turn_ms {
        Some(avg) => format!("{} {} · {} avg", a.tool_count, tools_word, compact_duration(avg)),
        None => format!("{} {}", a.tool_count, tools_word),
    };
    let activity_cell = col()
        .flex_1()
        .min_w_0()
        .px(px(9.))
        .py(px(8.))
        .gap(px(2.))
        .border_l_1()
        .border_color(rgb(colors.row_border))
        .child(div().text_size(label_size).text_color(rgb(colors.muted)).truncate().child("Activity"))
        .child(
            row()
                .items_baseline()
                .gap(px(3.))
                .child(div().text_size(value_size).line_height(relative(1.15)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(colors.text)).child(a.turn_count.to_string()))
                .child(div().text_size(px(crate::theme::scaled_ui(10.5))).text_color(rgb(colors.muted)).truncate().child(if a.turn_count == 1 { "turn" } else { "turns" })),
        )
        .child(div().text_size(sub_size).text_color(rgb(colors.quiet)).truncate().child(activity_sub));

    let kpi_strip = div()
        .flex()
        .border_b_1()
        .border_color(rgb(colors.row_border))
        .child(cache_cell)
        .child(output_cell)
        .child(activity_cell);

    // 2. Timeline section
    let turns_label = format!("{} {}", a.turn_count, if a.turn_count == 1 { "turn" } else { "turns" });
    let timeline_has_tokens = a.timeline.iter().any(|p| p.total > 0);
    let timeline_body = if timeline_has_tokens {
        let max_val = a.timeline.iter().map(|p| p.total.max(p.cached)).max().unwrap_or(1).max(1);
        let points = a.timeline.clone();
        let n = points.len().max(1);
        let hits: Vec<AnyElement> = points
            .iter()
            .enumerate()
            .map(|(i, pt)| {
                let tools_note = if pt.tools > 0 {
                    format!(" · {} {}", pt.tools, if pt.tools == 1 { "tool" } else { "tools" })
                } else {
                    String::new()
                };
                let tip = if pt.cached > 0 {
                    format!(
                        "#{} · {}{} · {} billed ({} cached) · {} out",
                        pt.turn,
                        pt.summary,
                        tools_note,
                        compact_tokens(pt.total),
                        compact_tokens(pt.cached),
                        compact_tokens(pt.output),
                    )
                } else if pt.output > 0 {
                    format!(
                        "#{} · {}{} · {} billed · {} out",
                        pt.turn,
                        pt.summary,
                        tools_note,
                        compact_tokens(pt.total),
                        compact_tokens(pt.output),
                    )
                } else {
                    format!("#{} · {}{} · {} tokens", pt.turn, pt.summary, tools_note, compact_tokens(pt.total))
                };
                div()
                    .id(("ctx-tl", i))
                    .absolute()
                    .top_0()
                    .h_full()
                    .left(relative(i as f32 / n as f32))
                    .w(relative(1. / n as f32))
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .into_any_element()
            })
            .collect();
        let first_turn = format!("#{}", a.timeline.first().map_or(1, |p| p.turn));
        let last_turn = (a.timeline.len() > 1).then(|| format!("#{}", a.timeline.last().map_or(1, |p| p.turn)));
        col()
            .mt(px(8.))
            .child(
                div()
                    .flex()
                    .h(px(74.))
                    .gap(px(6.))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(
                                canvas(|_, _, _| {}, move |b, _, window, _| paint_timeline(b, &points, max_val, colors, window))
                                    .size_full(),
                            )
                            .children(hits),
                    )
                    .child(
                        col()
                            .w(px(34.))
                            .flex_shrink_0()
                            .h_full()
                            .justify_between()
                            .items_end()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(9.5)))
                            .text_color(rgb(colors.quiet))
                            .child(compact_tokens(max_val))
                            .child(compact_tokens(max_val / 2))
                            .child("0"),
                    ),
            )
            .child(
                row()
                    .mt(px(4.))
                    .pr(px(40.))
                    .justify_between()
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(9.5)))
                    .text_color(rgb(colors.quiet))
                    .child(first_turn)
                    .children(last_turn),
            )
    } else {
        col().mt(px(6.)).child(
            div()
                .text_size(px(crate::theme::scaled_ui(11.)))
                .text_color(rgb(colors.quiet))
                .child("Token timeline updates as turns report usage."),
        )
    };

    let heavy_turn = a
        .timeline
        .iter()
        .filter(|p| p.tools >= 25)
        .max_by_key(|p| p.tools)
        .map(|p| (p.turn, p.tools));
    let timeline_section = col()
        .px(px(10.))
        .py(px(9.))
        .border_b_1()
        .border_color(rgb(colors.row_border))
        .child(
            row()
                .justify_between()
                .items_baseline()
                .child(
                    row()
                        .gap(px(6.))
                        .items_center()
                        .child(div().text_size(px(crate::theme::scaled_ui(12.))).font_weight(FontWeight::SEMIBOLD).text_color(rgb(colors.text)).child("Timeline"))
                        .when_some(heavy_turn, |r, (turn, tools)| {
                            let tip = format!(
                                "Turn #{turn} ran {tools} tool calls — splitting large tasks or using subagents lowers repeat prompt billing"
                            );
                            r.child(
                                div()
                                    .id("timeline-heavy-turn")
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(rgb(colors.amber_tint))
                                    .text_size(px(crate::theme::scaled_ui(9.5)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.amber))
                                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                    .child(format!("{tools} tools · #{turn}")),
                            )
                        }),
                )
                .child(div().text_size(px(crate::theme::scaled_ui(10.5))).text_color(rgb(colors.muted)).child(turns_label)),
        )
        .child(timeline_body);

    // 3. Top Spikes section
    let max_spike = if a.spikes_by_tokens {
        a.top_spikes.iter().map(|s| s.tokens).max().unwrap_or(1).max(1)
    } else {
        a.top_spikes.iter().map(|s| s.tools as u64).max().unwrap_or(1).max(1)
    };
    let mut spike_rows = col().mt(px(6.)).gap(px(7.));
    for (i, spike) in a.top_spikes.iter().enumerate() {
        let share = if a.spikes_by_tokens {
            spike.tokens as f32 / max_spike as f32
        } else {
            spike.tools as f32 / max_spike as f32
        };
        let value_text = if a.spikes_by_tokens {
            format!("+{}", compact_tokens(spike.tokens))
        } else {
            format!("{} {}", spike.tools, if spike.tools == 1 { "tool" } else { "tools" })
        };
        let tip = if a.spikes_by_tokens {
            format!("Turn #{} · {} · +{} tokens", spike.turn, spike.summary, compact_tokens(spike.tokens))
        } else {
            format!("Turn #{} · {} · {} tools", spike.turn, spike.summary, spike.tools)
        };
        spike_rows = spike_rows.child(
            col()
                .id(("ctx-spike", i))
                .gap(px(4.))
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .child(
                    row()
                        .gap(px(6.))
                        .items_center()
                        .child(
                            div()
                                .w(px(28.))
                                .flex_shrink_0()
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .text_color(rgb(colors.quiet))
                                .child(format!("#{}", spike.turn)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(crate::theme::scaled_ui(11.5)))
                                .text_color(rgb(colors.text))
                                .child(spike.summary.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(11.)))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text))
                                .child(value_text),
                        ),
                )
                .child(
                    div()
                        .h(px(2.5))
                        .w_full()
                        .rounded(px(1.5))
                        .overflow_hidden()
                        .bg(rgb(colors.row_border))
                        .child(
                            div()
                                .h_full()
                                .w(relative(share.clamp(0.03, 1.)))
                                .rounded(px(1.5))
                                .bg(rgb(colors.blue)),
                        ),
                ),
        );
    }

    let spikes_section = col()
        .px(px(10.))
        .py(px(9.))
        .child(
            row()
                .justify_between()
                .items_baseline()
                .child(div().text_size(px(crate::theme::scaled_ui(12.))).font_weight(FontWeight::SEMIBOLD).text_color(rgb(colors.text)).child("Top Spikes"))
                .child(div().text_size(px(crate::theme::scaled_ui(10.5))).text_color(rgb(colors.muted)).child("top 5")),
        )
        .when(a.top_spikes.is_empty(), |s| {
            s.child(
                div()
                    .mt(px(6.))
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .text_color(rgb(colors.quiet))
                    .child("No turn spikes recorded yet."),
            )
        })
        .when(!a.top_spikes.is_empty(), |s| s.child(spike_rows));

    col()
        .rounded(px(colors.corner(9.)))
        .bg(rgb(card_bg))
        .border_1()
        .border_color(rgb(colors.row_border))
        .overflow_hidden()
        .child(kpi_strip)
        .child(timeline_section)
        .child(spikes_section)
}

/// Stacked horizontal bar showing estimated context composition across categories.
fn breakdown_bar(colors: Palette, a: &ContextAudit, height: f32, id_prefix: &'static str) -> Div {
    let total = a.total_represented().max(1) as f32;
    let segments = [
        ("Instructions", a.instructions_tokens, colors.amber),
        ("Skills", a.skills_total_tokens(), colors.green),
        ("Tool outputs", a.tool_output_tokens(), colors.blue),
        ("Conversation", a.conversation_tokens, colors.lane(1)),
        ("System & schemas", a.system_residual_tokens, colors.quiet),
    ];
    let mut bar = row()
        .h(px(height))
        .w_full()
        .gap(px(1.5))
        .rounded(px(height / 2.))
        .overflow_hidden()
        .bg(rgb(colors.hover));
    for (i, (name, value, hue)) in segments.into_iter().enumerate() {
        if value == 0 {
            continue;
        }
        let share = (value as f32 / total).clamp(0.015, 1.);
        let tip = format!("{name} · ~{} ({:.0}%)", compact_tokens(value), value as f32 / total * 100.);
        bar = bar.child(
            div()
                .id((id_prefix, i))
                .h_full()
                .w(relative(share))
                .flex_shrink()
                .bg(rgb(hue))
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx)),
        );
    }
    bar
}

/// A side panel row: leading mark, a name that truncates, a quiet trailing note.
fn item(colors: Palette, lead: impl IntoElement, name: &str, note: impl IntoElement) -> Div {
    let (file, dir) = split_path(name);
    row()
        .h(px(28.))
        .mx_2()
        .px_2()
        .gap_2()
        .rounded(px(colors.corner(7.)))
        .child(lead)
        .child(
            line_with_detail(file.to_string(), (!dir.is_empty()).then(|| (dir.to_string().into(), rgb(colors.quiet).into())), 18.)
                .flex_1()
                .min_w_0(),
        )
        .child(note)
}

fn companion_status_pill(
    colors: Palette,
    index: usize,
    folder: PathBuf,
    state: &crate::companion::CompanionReadyState,
    cx: &mut Context<Workspace>,
) -> Stateful<Div> {
    let (dot_color, fg, bg, text, tip, clickable) = match state {
        crate::companion::CompanionReadyState::Warming => (
            colors.amber,
            colors.amber,
            colors.amber_tint,
            "Warming".to_string(),
            "Scanning companion repository symbols…".to_string(),
            false,
        ),
        crate::companion::CompanionReadyState::IndexingDocs => (
            colors.amber,
            colors.amber,
            colors.amber_tint,
            "Indexing…".to_string(),
            "Generating companion index docs in background…".to_string(),
            false,
        ),
        crate::companion::CompanionReadyState::L0Ready { files } => (
            colors.blue,
            colors.blue,
            colors.blue_tint,
            format!("L0 · {files}f"),
            "Zero-token Rust symbol index ready · click to generate deep index docs in background"
                .to_string(),
            true,
        ),
        crate::companion::CompanionReadyState::DocsFresh {
            docs_count,
            drift_pct,
        } => (
            colors.green,
            colors.green,
            colors.green_tint,
            format!("Docs · {docs_count}"),
            format!("{docs_count} companion index docs fresh ({drift_pct}% drift)"),
            false,
        ),
        crate::companion::CompanionReadyState::DocsStale { docs_count } => (
            colors.amber,
            colors.amber,
            colors.amber_tint,
            "Stale".to_string(),
            format!("{docs_count} companion index docs stale · click to refresh in background"),
            true,
        ),
    };

    div()
        .id(("companion-status", index))
        .flex_shrink_0()
        .h(px(18.))
        .px(px(5.))
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded(px(colors.corner(5.)))
        .bg(rgb(bg))
        .border_1()
        .border_color(Hsla::from(rgb(fg)).opacity(0.24))
        .text_color(rgb(fg))
        .font_family(mono())
        .text_size(px(crate::theme::scaled_mono(10.)))
        .font_weight(FontWeight::MEDIUM)
        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
        .when(clickable, |s| {
            s.cursor_pointer().on_click(cx.listener(move |s, _, _, cx| {
                s.index_companion_docs_headless(folder.clone(), cx);
            }))
        })
        .child(div().size(px(5.)).flex_shrink_0().rounded_full().bg(rgb(dot_color)))
        .child(text)
}

impl Workspace {
    fn open_companion_picker_menu(
        &mut self,
        project: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .dismissed
            .take()
            .is_some_and(|(a, at)| a == "add-folder" && at.elapsed() < Duration::from_millis(400))
        {
            return;
        }
        let Some(primary_root) = self.projects.get(project).and_then(|p| p.path.clone()) else {
            return;
        };
        let roots = self.projects[project].roots();
        let siblings = crate::companion::discover_sibling_repos(&primary_root, &roots);
        let weak = cx.entity().downgrade();
        let build: popover::Builder = Rc::new(move |cx| {
            let Some(ws_entity) = weak.upgrade() else {
                return Vec::new();
            };
            let ws = ws_entity.read(cx);
            let linked_folders: Vec<PathBuf> = ws
                .projects
                .get(project)
                .map(|p| p.folders.clone())
                .unwrap_or_default();
            let at_limit = linked_folders.len() >= crate::companion::MAX_COMPANION_REPOS;

            let mut entries = Vec::new();
            if at_limit {
                entries.push(crate::menu::Entry::Label(
                    format!(
                        "Limit reached ({}/{}) — unlink a repo first",
                        linked_folders.len(),
                        crate::companion::MAX_COMPANION_REPOS
                    )
                    .into(),
                ));
            }
            let mut registered_paths: Vec<PathBuf> = Vec::new();
            let mut project_items = Vec::new();
            for (idx, p) in ws.projects.iter().enumerate() {
                if idx == project {
                    continue;
                }
                let Some(path) = p.path.clone() else {
                    continue;
                };
                if ws.hidden_projects.contains(&path) {
                    continue;
                }
                registered_paths.push(path.clone());
                let linked = linked_folders.iter().any(|f| same_folder(f, &path));
                let target = weak.clone();
                let click_path = path.clone();
                let label = if linked {
                    format!("✓ {} {}", p.emoji, p.name)
                } else {
                    format!("{} {}", p.emoji, p.name)
                };
                project_items.push(crate::menu::Entry::Item(
                    crate::menu::Item::new(label)
                        .checked(linked)
                        .disabled(at_limit && !linked)
                        .on_click(move |_, cx| {
                            let _ = target.update(cx, |s, cx| {
                                s.toggle_companion_folder(project, click_path.clone(), cx);
                            });
                        }),
                ));
            }
            if !project_items.is_empty() {
                entries.push(crate::menu::Entry::Label("Projects".into()));
                entries.extend(project_items);
            }

            let mut sibling_items = Vec::new();
            for sibling in &siblings {
                if registered_paths.iter().any(|p| same_folder(p, sibling)) {
                    continue;
                }
                if sibling_items.len() >= 8 {
                    break;
                }
                let linked = linked_folders.iter().any(|f| same_folder(f, sibling));
                let target = weak.clone();
                let click_path = sibling.clone();
                let name = crate::model::folder_name(sibling);
                let label = if linked {
                    format!("✓ {name}")
                } else {
                    format!("⊕ {name}")
                };
                sibling_items.push(crate::menu::Entry::Item(
                    crate::menu::Item::new(label)
                        .checked(linked)
                        .disabled(at_limit && !linked)
                        .on_click(move |_, cx| {
                            let _ = target.update(cx, |s, cx| {
                                s.toggle_companion_folder(project, click_path.clone(), cx);
                            });
                        }),
                ));
            }
            if !sibling_items.is_empty() {
                entries.push(crate::menu::Entry::Label("Sibling Repos".into()));
                entries.extend(sibling_items);
            }

            if !entries.is_empty() {
                entries.push(crate::menu::Entry::Separator);
            }
            let browse = weak.clone();
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Browse Folder…")
                    .icon(Glyph::FolderPlus)
                    .disabled(at_limit)
                    .on_click(move |window, cx| {
                        let _ = browse.update(cx, |s, cx| {
                            s.add_folders(project, window, cx);
                        });
                    }),
            ));
            entries
        });
        self.open_popover(
            true,
            "add-folder",
            position,
            Corner::TopRight,
            260.,
            Some("Filter repos…"),
            build,
            window,
            cx,
        );
    }

    /// The primary project folder shown in the Context tab.
    fn folders_section(&self, cx: &mut Context<Self>) -> Option<Div> {
        let colors = palette(cx);
        let project = self.current_project();
        project.path.as_ref()?;
        let roots = project.roots();
        let primary = &roots[0];
        let primary_branch = self
            .git_snapshots
            .get(primary)
            .and_then(|s| s.as_ref().ok())
            .map(|s| s.branch.clone());
        let companion_count = roots.len().saturating_sub(1);

        let primary_row = item(
            colors,
            icon(IconName::Folder).text_color(rgb(colors.muted)),
            &tilde(primary),
            row()
                .gap_1()
                .when_some(primary_branch, |s, branch| {
                    s.child(branch_chip(colors, branch).max_w(px(120.)))
                }),
        )
        .id(("folder", 0usize))
        .hover(|s| s.bg(rgb(colors.hover)));

        Some(
            col()
                .child(
                    row()
                        .h(px(30.))
                        .px_3()
                        .gap_2()
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .text_color(rgb(colors.muted))
                        .child("Workspace")
                        .child(div().flex_1().h(px(1.)).bg(rgb(colors.row_border)))
                        .when(companion_count > 0, |s| {
                            s.child(
                                row()
                                    .id("jump-to-companions")
                                    .h(px(20.))
                                    .px(px(6.))
                                    .gap(px(4.))
                                    .items_center()
                                    .rounded(px(colors.corner(6.)))
                                    .cursor_pointer()
                                    .bg(rgb(colors.blue_tint))
                                    .text_color(rgb(colors.blue))
                                    .font_family(mono())
                                    .text_size(px(crate::theme::scaled_ui(10.5)))
                                    .hover(|s| s.bg(rgb(colors.hover)))
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.side = Side::Companions;
                                        cx.notify();
                                    }))
                                    .child(icon(Glyph::Link).size(px(11.)))
                                    .child(format!(
                                        "{companion_count}/{}",
                                        crate::companion::MAX_COMPANION_REPOS
                                    )),
                            )
                        }),
                )
                .child(primary_row),
        )
    }

    /// Dedicated section for linked companion repositories and multi-repo indexing.
    fn companions_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let project = self.current_project();
        if project.path.is_none() {
            return col().p_3().child(
                div()
                    .p_3()
                    .rounded(px(colors.corner(9.)))
                    .bg(rgb(blend(colors.background, colors.panel, 0.45)))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .text_color(rgb(colors.muted))
                    .child("Open a project folder to link companion repositories."),
            );
        }

        let index = self.project;
        let roots = project.roots();
        let companion_count = roots.len().saturating_sub(1);
        let max_companions = crate::companion::MAX_COMPANION_REPOS;
        let at_limit = companion_count >= max_companions;

        let mut companion_rows = col();
        for (i, root) in roots.iter().enumerate().skip(1) {
            let cached = crate::companion::cached_status_nonblocking(root);
            if cached.is_none() {
                self.warm_companion_repo(root.clone(), cx);
            }
            let (name, stack, state) = match cached {
                Some(status) => (status.name, status.stack, status.state),
                None => (
                    crate::model::folder_name(root),
                    String::new(),
                    crate::companion::CompanionReadyState::Warming,
                ),
            };
            let branch = self
                .git_snapshots
                .get(root)
                .and_then(|s| s.as_ref().ok())
                .map(|s| s.branch.clone());
            let group = SharedString::from(format!("folder-{i}"));
            let remove_folder = root.clone();
            let index_folder = root.clone();
            let is_indexing = matches!(state, crate::companion::CompanionReadyState::IndexingDocs);
            let row_tip = if stack.is_empty() {
                tilde(root)
            } else {
                format!("{} · {stack}", tilde(root))
            };

            companion_rows = companion_rows.child(
                row()
                    .id(("folder", i))
                    .relative()
                    .h(px(32.))
                    .mx_2()
                    .px_2()
                    .gap(px(6.))
                    .rounded(px(colors.corner(7.)))
                    .group(group.clone())
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .child(icon(Glyph::Link).text_color(rgb(colors.muted)))
                    .child(
                        div()
                            .id(("companion-name", i))
                            .flex_1()
                            .min_w_0()
                            .tooltip(move |w, cx| Tooltip::new(row_tip.clone()).build(w, cx))
                            .child(one_line(name, 18.).w_full()),
                    )
                    .child(companion_status_pill(colors, i, root.clone(), &state, cx))
                    .when_some(branch, |s, branch| {
                        s.child(
                            branch_chip(colors, branch)
                                .max_w(px(80.))
                                .group_hover(group.clone(), |s| s.invisible()),
                        )
                    })
                    .child(
                        row()
                            .absolute()
                            .right(px(6.))
                            .gap(px(2.))
                            .px(px(2.))
                            .rounded(px(colors.corner(6.)))
                            .bg(rgb(colors.hover))
                            .invisible()
                            .group_hover(group, |s| s.visible())
                            .when(!is_indexing, |s| {
                                s.child(
                                    compact_icon_button(
                                        colors,
                                        ("index-companion", i),
                                        Glyph::Sparkle,
                                        "Index companion docs in background (zero distraction)",
                                    )
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.index_companion_docs_headless(index_folder.clone(), cx);
                                    })),
                                )
                            })
                            .child(
                                compact_icon_button(
                                    colors,
                                    ("remove-folder", i),
                                    IconName::Close,
                                    "Remove from project",
                                )
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.remove_folder(index, &remove_folder, cx);
                                })),
                            ),
                    ),
            );
        }

        let quota_bg = if at_limit { colors.amber_tint } else { colors.hover };
        let quota_fg = if at_limit { colors.amber } else { colors.muted };
        let card_bg = blend(colors.background, colors.panel, 0.45);

        let mut page = col()
            .pb_3()
            .child(
                row()
                    .h(px(34.))
                    .pl_3()
                    .pr_2()
                    .gap_2()
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .text_color(rgb(colors.muted))
                    .child("Companion Repos")
                    .child(
                        row()
                            .h(px(18.))
                            .px(px(6.))
                            .items_center()
                            .rounded(px(colors.corner(5.)))
                            .bg(rgb(quota_bg))
                            .font_family(mono())
                            .text_size(px(crate::theme::scaled_ui(10.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(quota_fg))
                            .child(format!("{companion_count}/{max_companions}")),
                    )
                    .child(div().flex_1().h(px(1.)).bg(rgb(colors.row_border)))
                    .child(
                        self.anchor(
                            "add-folder",
                            compact_icon_button(
                                colors,
                                "add-folder",
                                Glyph::FolderPlus,
                                if at_limit {
                                    "Limit of 3 companion repos reached"
                                } else {
                                    "Link a companion repository"
                                },
                            )
                            .when(at_limit, |s| s.opacity(0.4))
                            .when(!at_limit, |s| {
                                s.on_click(cx.listener(move |s, ev: &ClickEvent, window, cx| {
                                    s.open_companion_picker_menu(index, ev.position(), window, cx);
                                }))
                            }),
                        ),
                    ),
            );

        if companion_count == 0 {
            page = page.child(
                col()
                    .mx_3()
                    .p_3()
                    .gap(px(10.))
                    .rounded(px(colors.corner(9.)))
                    .bg(rgb(card_bg))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .child(
                        div()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .text_color(rgb(colors.muted))
                            .child(format!(
                                "Link up to {max_companions} companion repositories (backend, shared packages, docs) to warm zero-token L0 symbol indexes and build background docs without bloating thread context."
                            )),
                    )
                    .child(
                        row()
                            .id("link-companion-empty-btn")
                            .h(px(28.))
                            .px(px(10.))
                            .gap(px(6.))
                            .items_center()
                            .justify_center()
                            .rounded(px(colors.corner(7.)))
                            .cursor_pointer()
                            .bg(rgb(colors.blue_tint))
                            .border_1()
                            .border_color(Hsla::from(rgb(colors.blue)).opacity(0.28))
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.blue))
                            .hover(|s| s.bg(rgb(colors.hover)))
                            .on_click(cx.listener(move |s, ev: &ClickEvent, window, cx| {
                                s.open_companion_picker_menu(index, ev.position(), window, cx);
                            }))
                            .child(icon(Glyph::FolderPlus).size(px(13.)))
                            .child("Link companion repo…"),
                    ),
            );
        } else {
            page = page.child(companion_rows);
            if at_limit {
                page = page.child(
                    div()
                        .mx_3()
                        .mt(px(8.))
                        .px(px(10.))
                        .py(px(7.))
                        .rounded(px(colors.corner(7.)))
                        .bg(rgb(colors.amber_tint))
                        .text_size(px(crate::theme::scaled_ui(11.)))
                        .text_color(rgb(colors.amber))
                        .child(format!(
                            "Limit of {max_companions} companion repos reached. Remove one to link another."
                        )),
                );
            }
        }

        page = page.child(self.companions_dev_servers_bar(cx));

        page
    }

    fn context_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let Some(thread) = self.current_thread() else {
            return col()
                .pb_3()
                .children(self.folders_section(cx))
                .children(self.codebase_index_row(cx));
        };
        let project = self.current_project();
        let meter = match thread.usage {
            Some((used, size)) if size > 0 => {
                let share = (used as f32 / size as f32).min(1.);
                // The bar warms as the window fills: it starts blue and its
                // leading edge blends toward an orange-red.
                let hot = if colors.dark { 0xef6a45 } else { 0xd4462a };
                let edge = blend(colors.blue, hot, share * share);
                let fill = linear_gradient(
                    90.,
                    linear_color_stop(rgb(colors.blue), 0.),
                    linear_color_stop(rgb(edge), 1.),
                );
                col()
                    .child(
                        row()
                            .items_end()
                            .gap(px(6.))
                            .pb_2()
                            .child(div().text_size(px(crate::theme::scaled_ui(20.))).line_height(relative(1.1)).font_weight(FontWeight::MEDIUM).child(tokens(used)))
                            .child(label(colors, format!("of {} tokens", tokens(size))))
                            .child(div().flex_1())
                            .child(label(colors, format!("{:.0}%", share * 100.))),
                    )
                    .child(
                        div()
                            .h(px(6.))
                            .rounded(px(3.))
                            .overflow_hidden()
                            .bg(rgb(colors.hover))
                            .child(div().h_full().w(relative(share)).bg(fill)),
                    )
                    .child(
                        row()
                            .pt_2()
                            .gap_2()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .text_color(rgb(colors.muted))
                            .child(format!("{} left", tokens(size.saturating_sub(used))))
                            .child(div().flex_1())
                            .when_some(thread.cost.as_ref(), |s, (amount, currency)| s.child(money(*amount, currency))),
                    )
            }
            _ => col(),
        };
        let mut plan = col();
        for (step, text) in &thread.plan {
            plan = plan.child(
                row()
                    .h(px(26.))
                    .px_3()
                    .gap_2()
                    .child(match step {
                        Step::Done => icon(IconName::CircleCheck).text_color(rgb(colors.green)).into_any_element(),
                        // Nothing is in progress once the turn has ended.
                        Step::Doing if thread.state.busy() => spinner(colors).into_any_element(),
                        Step::Doing | Step::Todo => icon(Glyph::CircleDashed).text_color(rgb(colors.quiet)).into_any_element(),
                    })
                    .child(one_line(text.clone(), 18.).flex_1().min_w_0().when(*step == Step::Done, |s| s.text_color(rgb(colors.muted)))),
            );
        }

        let analytics = thread.analytics();
        let has_analytics =
            analytics.turn_count > 0 || analytics.has_token_breakdown || analytics.tool_count > 0;
        let agent_name = self
            .settings
            .agents
            .get(thread.agent)
            .map_or("", |a| a.name.as_str());
        let found = self
            .instructions
            .get(&project.path)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let skills = self
            .skills
            .get(&project.path)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let audit =
            thread.context_audit(agent_name, found, skills, self.ztk_active_for(thread.agent));
        let has_breakdown = audit.total_represented() > 0;

        // Compact breakdown legend directly under the context meter.
        let breakdown_strip = {
            let legend_items: [(&str, u64, u32); 5] = [
                ("Inst", audit.instructions_tokens, colors.amber),
                ("Skills", audit.skills_total_tokens(), colors.green),
                ("Tools", audit.tool_output_tokens(), colors.blue),
                ("Chat", audit.conversation_tokens, colors.lane(1)),
                ("Sys", audit.system_residual_tokens, colors.quiet),
            ];
            let mut chips = div().flex().flex_wrap().gap_x(px(8.)).gap_y(px(3.)).mt(px(6.));
            for (name, val, hue) in legend_items {
                if val == 0 {
                    continue;
                }
                chips = chips.child(
                    row()
                        .gap(px(4.))
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .text_color(rgb(colors.muted))
                        .child(div().size(px(6.)).rounded_full().bg(rgb(hue)))
                        .child(format!("{name} ~{}", compact_tokens(val))),
                );
            }
            let skills_cta = if audit.loaded_skills.is_empty() {
                format!("Skills ({}) →", audit.available_skills.len())
            } else {
                format!("{} loaded →", audit.loaded_skills.len())
            };
            col()
                .px_3()
                .pb_2()
                .child(breakdown_bar(colors, &audit, 5., "ctx-brk"))
                .child(chips)
                .child(
                    row()
                        .mt(px(5.))
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("open-budget-tab")
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(colors.corner(5.)))
                                .cursor_pointer()
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .text_color(rgb(colors.blue))
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.side = Side::Budget;
                                    cx.notify();
                                }))
                                .child("Token drains →"),
                        )
                        .child(
                            div()
                                .id("open-skills-tab")
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(colors.corner(5.)))
                                .cursor_pointer()
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .text_color(rgb(colors.muted))
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.side = Side::Skills;
                                    cx.notify();
                                }))
                                .child(skills_cta),
                        ),
                )
        };

        // Instruction files agents conventionally load, found on disk.
        let mut instructions = col();
        for (i, doc) in found.iter().enumerate() {
            let shown = match project.path.as_deref().and_then(|root| doc.path.strip_prefix(root).ok()) {
                Some(rel) => rel.to_string_lossy().into_owned(),
                None => tilde(&doc.path),
            };
            let path = doc.path.clone();
            let note = row()
                .gap(px(6.))
                .child(
                    div()
                        .font_family(crate::theme::mono())
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .text_color(rgb(colors.quiet))
                        .child(format!("~{}", compact_tokens(doc.est_tokens))),
                )
                .child(label(colors, doc.scope));
            instructions = instructions.child(
                item(colors, icon(Glyph::FileText).text_color(rgb(colors.muted)), &shown, note)
                    .id(("instruction", i))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .on_click(cx.listener(move |s, _, _, cx| s.open(TabKind::File(path.clone()), cx))),
            );
        }
        let folders = self.folders_section(cx);
        let codebase_index = self.codebase_index_row(cx);
        let dead_ctx = crate::context_gc::analyze_dead_context(thread);
        let dead_ctx_row = row()
            .px_3()
            .py(px(6.))
            .gap_2()
            .items_center()
            .justify_between()
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text))
                            .child("Dead Context"),
                    )
                    .child(
                        div()
                            .text_size(px(crate::theme::scaled_ui(10.5)))
                            .text_color(rgb(colors.muted))
                            .child(format!(
                                "~{} dead · {}% · {} superseded reads · {} stale outputs",
                                dead_ctx.dead_tokens,
                                dead_ctx.dead_pct,
                                dead_ctx.superseded_reads,
                                dead_ctx.stale_tool_outputs
                            )),
                    ),
            )
            .child(
                div()
                    .id("purge-dead-context")
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(colors.corner(5.)))
                    .bg(rgb(colors.hover))
                    .cursor_pointer()
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(colors.text))
                    .hover(|s| s.bg(rgb(colors.selected)))
                    .on_click(cx.listener(|s, _, _, cx| s.purge_dead_context(cx)))
                    .child("Purge"),
            );
        col()
            .pb_3()
            .children(folders)
            .when(thread.usage.is_some_and(|(_, size)| size > 0), |s| {
                s.child(col().px_3().pt_3().pb_2().child(meter))
            })
            .when(has_breakdown, |s| s.child(breakdown_strip))
            .when(dead_ctx.dead_tokens > 0 && !thread.state.busy(), |s| {
                s.child(dead_ctx_row)
            })
            .children(codebase_index)
            .when(!thread.plan.is_empty(), |s| {
                let total = thread.plan.len();
                let done = thread.plan.iter().filter(|(step, _)| *step == Step::Done).count();
                s.child(section(colors, format!("Plan · {done} of {total} done"), None)).child(plan)
            })
            .when(has_analytics, |s| {
                s.child(col().px_3().pt_2().pb_1().child(context_analytics_card(colors, &analytics)))
            })
            .when(!found.is_empty(), |s| s.child(section(colors, "Instructions", Some(found.len()))).child(instructions))
    }

    fn copy_context_audit(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.current_thread() else { return };
        let project = self.current_project();
        let agent_name = self
            .settings
            .agents
            .get(thread.agent)
            .map_or("Agent", |a| a.name.as_str());
        let found = self
            .instructions
            .get(&project.path)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let skills = self
            .skills
            .get(&project.path)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let analytics = thread.analytics();
        let audit =
            thread.context_audit(agent_name, found, skills, self.ztk_active_for(thread.agent));
        let ztk_telemetry = crate::ztk::load_telemetry(thread.created_at.map(|ms| ms / 1000));
        let report = audit.to_markdown(
            thread.title.as_ref(),
            agent_name,
            &analytics,
            found,
            Some(&self.audit_history),
            Some(&ztk_telemetry),
        );
        cx.write_to_clipboard(ClipboardItem::new_string(report));
        let copied_at = Instant::now();
        self.audit_copied_at = Some(copied_at);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1800)).await;
            let _ = this.update(cx, |s, cx| {
                if s.audit_copied_at == Some(copied_at) {
                    s.audit_copied_at = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn budget_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let Some(thread) = self.current_thread() else {
            return col();
        };
        let project = self.current_project();
        let agent_name = self
            .settings
            .agents
            .get(thread.agent)
            .map_or("", |a| a.name.as_str());
        let found = self
            .instructions
            .get(&project.path)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let all_skills = self
            .skills
            .get(&project.path)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let ztk_active = self.ztk_active_for(thread.agent);
        let audit = thread.context_audit(agent_name, found, all_skills, ztk_active);
        let ztk_telemetry = crate::ztk::load_telemetry(thread.created_at.map(|ms| ms / 1000));
        let card_bg = blend(colors.background, colors.panel, 0.45);
        let denom = audit.total_represented().max(1) as f64;

        // 1. Token Depletion card (breakdown bar + category rows + biggest drains)
        let tool_detail = {
            let mut parts = Vec::new();
            if audit.tool_read_tokens > 0 {
                parts.push(format!("read {}", compact_tokens(audit.tool_read_tokens)));
            }
            if audit.tool_run_tokens > 0 {
                parts.push(format!("run {}", compact_tokens(audit.tool_run_tokens)));
            }
            if audit.tool_edit_tokens > 0 {
                parts.push(format!("edit {}", compact_tokens(audit.tool_edit_tokens)));
            }
            if audit.tool_search_tokens > 0 {
                parts.push(format!("search {}", compact_tokens(audit.tool_search_tokens)));
            }
            parts.join(" · ")
        };
        let skill_detail = format!(
            "loaded {} · catalog {}",
            compact_tokens(audit.skills_loaded_tokens),
            compact_tokens(audit.skills_frontmatter_tokens)
        );
        let buckets: [(&str, String, u64, u32); 5] = [
            ("System & schemas", "prompt + MCP tools".into(), audit.system_residual_tokens, colors.quiet),
            ("Tool outputs", tool_detail, audit.tool_output_tokens(), colors.blue),
            ("Skills", skill_detail, audit.skills_total_tokens(), colors.green),
            ("Instructions", format!("{} files", found.len()), audit.instructions_tokens, colors.amber),
            ("Conversation", "prompts & replies".into(), audit.conversation_tokens, colors.lane(1)),
        ];
        let mut bucket_rows = col().mt(px(8.)).gap(px(5.));
        for (name, detail, value, hue) in buckets {
            if value == 0 {
                continue;
            }
            let pct = value as f64 / denom * 100.0;
            bucket_rows = bucket_rows.child(
                row()
                    .gap(px(6.))
                    .items_center()
                    .child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(rgb(hue)))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(px(crate::theme::scaled_ui(11.5))).text_color(rgb(colors.text)).truncate().child(name))
                            .when(!detail.is_empty(), |c| {
                                c.child(div().text_size(px(crate::theme::scaled_ui(10.))).text_color(rgb(colors.quiet)).truncate().child(detail))
                            }),
                    )
                    .child(
                        row()
                            .gap(px(6.))
                            .flex_shrink_0()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(10.5)))
                            .child(div().text_color(rgb(colors.text)).child(format!("~{}", compact_tokens(value))))
                            .child(div().w(px(28.)).text_right().text_color(rgb(colors.quiet)).child(format!("{pct:.0}%"))),
                    ),
            );
        }

        let bloat_warning = bloat_guard_warning(&audit);
        let highlight_compact = (audit.window_size > 0
            && audit.used_tokens.saturating_mul(2) >= audit.window_size)
            || bloat_warning.is_some();
        let mut unloaded_skills_count = 0usize;
        let mut passive_skill_tokens = 0u64;
        for skill in &audit.available_skills {
            if !audit
                .loaded_skills
                .iter()
                .any(|l| l.name.eq_ignore_ascii_case(&skill.name))
            {
                unloaded_skills_count += 1;
                passive_skill_tokens += skill.frontmatter_tokens;
            }
        }
        let header_usage = if audit.window_size > 0 && audit.used_tokens > 0 {
            let pct = (audit.used_tokens as f64 / audit.window_size as f64 * 100.0).min(100.0);
            format!(
                "~{} / {} ({pct:.0}%)",
                compact_tokens(audit.used_tokens),
                compact_tokens(audit.window_size),
            )
        } else if audit.total_represented() > 0 {
            format!(
                "~{}{}",
                compact_tokens(audit.total_represented()),
                if audit.scaled_to_window { " est." } else { "" }
            )
        } else {
            "empty".into()
        };

        let breakdown_card = col()
            .px(px(10.))
            .py(px(9.))
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .child(
                col()
                    .gap(px(2.))
                    .child(
                        row()
                            .justify_between()
                            .items_baseline()
                            .gap(px(6.))
                            .child(div().text_size(px(crate::theme::scaled_ui(12.))).font_weight(FontWeight::SEMIBOLD).text_color(rgb(colors.text)).child("Token Depletion"))
                            .child(
                                div()
                                    .font_family(crate::theme::mono())
                                    .text_size(px(crate::theme::scaled_ui(10.5)))
                                    .text_color(rgb(if highlight_compact { colors.blue } else { colors.muted }))
                                    .child(header_usage),
                            ),
                    )
                    .when_some(thread.cost.as_ref(), |c, (amount, currency)| {
                        c.child(
                            row()
                                .justify_end()
                                .child(
                                    div()
                                        .font_family(crate::theme::mono())
                                        .text_size(px(crate::theme::scaled_ui(10.5)))
                                        .text_color(rgb(colors.muted))
                                        .child(money(*amount, currency)),
                                ),
                        )
                    }),
            )
            .when(audit.total_represented() > 0, |s| {
                s.child(div().mt(px(8.)).child(breakdown_bar(colors, &audit, 6., "sk-brk")))
                    .child(bucket_rows)
            })
            .when(audit.total_represented() == 0, |s| {
                s.child(
                    div()
                        .mt(px(6.))
                        .text_size(px(crate::theme::scaled_ui(11.)))
                        .text_color(rgb(colors.quiet))
                        .child("Start a turn to measure what consumes your context window."),
                )
            })
            .when(passive_skill_tokens >= 300 && unloaded_skills_count > 0, |s| {
                s.child(
                    row()
                        .mt(px(8.))
                        .px(px(8.))
                        .py(px(5.))
                        .gap(px(6.))
                        .justify_between()
                        .items_center()
                        .rounded(px(colors.corner(6.)))
                        .bg(rgb(colors.amber_tint))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .text_color(rgb(colors.amber))
                                .child(format!(
                                    "{unloaded_skills_count} unused skills · ~{} catalog waste",
                                    compact_tokens(passive_skill_tokens),
                                )),
                        )
                        .when(project.path.is_some(), |r| {
                            r.child(
                                div()
                                    .id("budget-trim-skills")
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .text_size(px(crate::theme::scaled_ui(10.5)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.blue))
                                    .hover(|h| h.underline())
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.side = Side::Skills;
                                        cx.notify();
                                    }))
                                    .child("Profiles →"),
                            )
                        }),
                )
            })
            .when_some(bloat_warning, |s, warning| {
                s.child(
                    row()
                        .id("budget-bloat-warning")
                        .debug_selector(|| "budget-bloat-warning".into())
                        .mt(px(8.))
                        .px(px(8.))
                        .py(px(5.))
                        .gap(px(6.))
                        .justify_between()
                        .items_center()
                        .rounded(px(colors.corner(6.)))
                        .bg(rgb(colors.amber_tint))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .text_color(rgb(colors.amber))
                                .child(warning),
                        )
                        .child(
                            div()
                                .id("budget-bloat-handoff")
                                .flex_shrink_0()
                                .cursor_pointer()
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.blue))
                                .hover(|h| h.underline())
                                .on_click(cx.listener(|s, _, window, cx| {
                                    s.compact_and_continue(window, cx);
                                }))
                                .child("Handoff →"),
                        ),
                )
            })
            .child(
                row()
                    .mt(px(8.))
                    .gap(px(6.))
                    .child(
                        row()
                            .id("compact-and-continue-btn")
                            .debug_selector(|| "compact-and-continue-btn".into())
                            .flex_1()
                            .justify_center()
                            .gap(px(6.))
                            .h(px(26.))
                            .rounded(px(colors.corner(6.)))
                            .cursor_pointer()
                            .bg(rgb(if highlight_compact { colors.blue_tint } else { colors.hover }))
                            .border_1()
                            .border_color(rgb(if highlight_compact { colors.blue } else { colors.border }))
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(if highlight_compact { colors.blue } else { colors.text }))
                            .hover(move |s| {
                                if highlight_compact {
                                    s.opacity(0.9)
                                } else {
                                    s.bg(rgb(colors.selected))
                                }
                            })
                            .tooltip(|w, cx| {
                                Tooltip::new("Compact this thread into a summary and continue in a fresh session")
                                    .build(w, cx)
                            })
                            .on_click(cx.listener(|s, _, window, cx| s.compact_and_continue(window, cx)))
                            .child(icon(Glyph::Archive).size(px(12.)))
                            .child("Compact & Continue"),
                    )
                    .child(
                        row()
                            .id("handoff-with-note-btn")
                            .debug_selector(|| "handoff-with-note-btn".into())
                            .flex_1()
                            .justify_center()
                            .gap(px(6.))
                            .h(px(26.))
                            .rounded(px(colors.corner(6.)))
                            .cursor_pointer()
                            .bg(rgb(colors.hover))
                            .border_1()
                            .border_color(rgb(colors.border))
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text))
                            .hover(move |s| s.bg(rgb(colors.selected)))
                            .tooltip(|w, cx| {
                                Tooltip::new("Have the current agent write a handoff note and continue in a fresh thread")
                                    .build(w, cx)
                            })
                            .on_click(cx.listener(|s, _, window, cx| s.request_fresh_handoff(true, window, cx)))
                            .child(icon(Glyph::Pencil).size(px(12.)))
                            .child("Hand off with Note"),
                    ),
            );

        // 2. Biggest Drains (top individual contributors)
        let max_drain = audit.top_contributors.iter().map(|c| c.est_tokens).max().unwrap_or(1).max(1);
        let mut drain_rows = col().mt(px(6.)).gap(px(7.));
        for (i, contrib) in audit.top_contributors.iter().enumerate() {
            let hue = depletion_color(colors, contrib.kind);
            let share = (contrib.est_tokens as f32 / max_drain as f32).clamp(0.03, 1.);
            let tip = format!(
                "{} ({}) · ~{} tokens{}",
                contrib.label,
                contrib.kind.label(),
                compact_tokens(contrib.est_tokens),
                if contrib.detail.is_empty() { String::new() } else { format!(" · {}", contrib.detail) }
            );
            let path = contrib.path.clone();
            let row_el = col()
                .id(("ctx-drain", i))
                .gap(px(3.))
                .rounded(px(colors.corner(5.)))
                .when(path.is_some(), |s| s.cursor_pointer().hover(|h| h.bg(rgb(colors.hover))))
                .when_some(path, |s, p| s.on_click(cx.listener(move |s, _, _, cx| s.open(TabKind::File(p.clone()), cx))))
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .child(
                    row()
                        .gap(px(6.))
                        .items_center()
                        .child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(rgb(hue)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(crate::theme::scaled_ui(11.5)))
                                .text_color(rgb(colors.text))
                                .child(contrib.label.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text))
                                .child(format!("~{}", compact_tokens(contrib.est_tokens))),
                        ),
                )
                .child(
                    div()
                        .h(px(2.5))
                        .w_full()
                        .rounded(px(1.5))
                        .overflow_hidden()
                        .bg(rgb(colors.row_border))
                        .child(div().h_full().w(relative(share)).rounded(px(1.5)).bg(rgb(hue))),
                );
            drain_rows = drain_rows.child(row_el);
        }

        let drains_card = col()
            .px(px(10.))
            .py(px(9.))
            .child(
                row()
                    .justify_between()
                    .items_baseline()
                    .child(div().text_size(px(crate::theme::scaled_ui(12.))).font_weight(FontWeight::SEMIBOLD).text_color(rgb(colors.text)).child("Biggest Drains"))
                    .child(div().text_size(px(crate::theme::scaled_ui(10.5))).text_color(rgb(colors.muted)).child(format!("top {}", audit.top_contributors.len().max(1)))),
            )
            .when(audit.top_contributors.is_empty(), |s| {
                s.child(div().mt(px(6.)).text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child("No contributors measured yet."))
            })
            .when(!audit.top_contributors.is_empty(), |s| s.child(drain_rows));

        let depletion_panel = col()
            .px_3()
            .pt_3()
            .pb_1()
            .child(
                col()
                    .rounded(px(colors.corner(9.)))
                    .bg(rgb(card_bg))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .overflow_hidden()
                    .child(breakdown_card)
                    .child(drains_card),
            );

        // 3. Workflow Signals (auto-detected actionable findings)
        let insights_box = (!audit.insights.is_empty()).then(|| {
            let mut list = col().gap(px(5.)).mt(px(5.));
            for note in &audit.insights {
                list = list.child(
                    row()
                        .items_start()
                        .gap(px(6.))
                        .child(div().mt(px(5.)).size(px(4.)).flex_shrink_0().rounded_full().bg(rgb(colors.amber)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(crate::theme::scaled_ui(11.)))
                                .line_height(relative(1.35))
                                .text_color(rgb(colors.muted))
                                .child(note.clone()),
                        ),
                );
            }
            col().px_3().pt_2().pb_1().child(
                col()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(colors.corner(9.)))
                    .bg(rgb(card_bg))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .child(div().text_size(px(crate::theme::scaled_ui(11.5))).font_weight(FontWeight::SEMIBOLD).text_color(rgb(colors.text)).child("Workflow Signals"))
                    .child(list),
            )
        });

        // 3b. ztk Shell Compression savings & quick toggle card
        let ztk_installed = self.ztk_status.installed();
        let (ztk_badge_label, ztk_badge_bg, ztk_badge_fg) = if !ztk_installed {
            ("Install", colors.amber_tint, colors.amber)
        } else if ztk_active {
            ("Active", colors.green_tint, colors.green)
        } else {
            ("Off", colors.hover, colors.muted)
        };
        let has_ztk_stats = ztk_telemetry.all_time.runs > 0 || ztk_telemetry.thread.runs > 0;
        let ztk_copy_id: ElementId = "budget-copy-ztk-install".into();
        let ztk_copied = super::md::recently_copied(&ztk_copy_id);
        let mut ztk_cmd_rows = col().mt(px(6.)).gap(px(4.));
        for cmd in ztk_telemetry.all_time.top_commands.iter().take(4) {
            ztk_cmd_rows = ztk_cmd_rows.child(
                row()
                    .gap(px(6.))
                    .items_center()
                    .text_size(px(crate::theme::scaled_ui(10.5)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(crate::theme::mono())
                            .text_color(rgb(colors.text))
                            .child(format!("{} ({}×)", cmd.command, cmd.runs)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(crate::theme::mono())
                            .text_color(rgb(colors.muted))
                            .child(format!("~{}", compact_tokens(cmd.saved_tokens()))),
                    )
                    .child(
                        div()
                            .w(px(34.))
                            .flex_shrink_0()
                            .text_right()
                            .font_family(crate::theme::mono())
                            .text_color(rgb(colors.green))
                            .child(format!("-{:.0}%", cmd.reduction_pct())),
                    ),
            );
        }
        let ztk_card = col().px_3().pt_2().pb_1().child(
            col()
                .rounded(px(colors.corner(9.)))
                .bg(rgb(card_bg))
                .border_1()
                .border_color(rgb(colors.row_border))
                .overflow_hidden()
                .child(
                    row()
                        .px(px(10.))
                        .py(px(8.))
                        .justify_between()
                        .items_center()
                        .border_b_1()
                        .border_color(rgb(colors.row_border))
                        .child(
                            row()
                                .gap(px(6.))
                                .items_center()
                                .child(icon(Glyph::Zap).size(px(12.5)).text_color(rgb(if ztk_active { colors.green } else { colors.muted })))
                                .child(
                                    div()
                                        .text_size(px(crate::theme::scaled_ui(11.5)))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(colors.text))
                                        .child("ztk Compression"),
                                ),
                        )
                        .child(
                            row()
                                .h(px(18.))
                                .px(px(6.))
                                .rounded_full()
                                .bg(rgb(ztk_badge_bg))
                                .text_size(px(crate::theme::scaled_ui(10.)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(ztk_badge_fg))
                                .child(ztk_badge_label),
                        ),
                )
                .when(has_ztk_stats, |s| {
                    let th = &ztk_telemetry.thread;
                    let all = &ztk_telemetry.all_time;
                    s.child(
                        div()
                            .flex()
                            .border_b_1()
                            .border_color(rgb(colors.row_border))
                            .child(
                                col()
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(10.))
                                    .py(px(7.))
                                    .gap(px(1.))
                                    .child(div().text_size(px(crate::theme::scaled_ui(10.))).text_color(rgb(colors.muted)).child("This thread"))
                                    .child(
                                        div()
                                            .font_family(crate::theme::mono())
                                            .text_size(px(crate::theme::scaled_ui(13.)))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(if th.runs > 0 { colors.green } else { colors.quiet }))
                                            .child(if th.runs > 0 {
                                                format!("~{}", compact_tokens(th.saved_tokens()))
                                            } else {
                                                "—".into()
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(10.)))
                                            .text_color(rgb(colors.quiet))
                                            .truncate()
                                            .child(if th.runs > 0 {
                                                format!("{:.0}% · {} cmds", th.reduction_pct(), th.runs)
                                            } else {
                                                "0 cmds".into()
                                            }),
                                    ),
                            )
                            .child(
                                col()
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(10.))
                                    .py(px(7.))
                                    .gap(px(1.))
                                    .border_l_1()
                                    .border_color(rgb(colors.row_border))
                                    .child(div().text_size(px(crate::theme::scaled_ui(10.))).text_color(rgb(colors.muted)).child("All time"))
                                    .child(
                                        div()
                                            .font_family(crate::theme::mono())
                                            .text_size(px(crate::theme::scaled_ui(13.)))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(colors.text))
                                            .child(format!("~{}", compact_tokens(all.saved_tokens()))),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(10.)))
                                            .text_color(rgb(colors.quiet))
                                            .truncate()
                                            .child(format!("{:.0}% · {} cmds", all.reduction_pct(), all.runs)),
                                    ),
                            ),
                    )
                    .when(!ztk_telemetry.all_time.top_commands.is_empty(), |c| {
                        c.child(col().px(px(10.)).pb(px(8.)).child(ztk_cmd_rows))
                    })
                })
                .when(!has_ztk_stats && ztk_active, |s| {
                    s.child(
                        div()
                            .px(px(10.))
                            .py(px(8.))
                            .text_size(px(crate::theme::scaled_ui(10.5)))
                            .text_color(rgb(colors.quiet))
                            .child("Active — compressed command savings appear here as agents run shell tools."),
                    )
                })
                .when(ztk_installed && !ztk_active, |s| {
                    s.child(
                        col()
                            .px(px(10.))
                            .py(px(8.))
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(crate::theme::scaled_ui(10.5)))
                                    .text_color(rgb(colors.muted))
                                    .child("Strip verbose git, test, and search output before it consumes context."),
                            )
                            .child(
                                row()
                                    .id("budget-enable-ztk")
                                    .justify_center()
                                    .gap(px(6.))
                                    .h(px(25.))
                                    .rounded(px(colors.corner(6.)))
                                    .cursor_pointer()
                                    .bg(rgb(colors.green_tint))
                                    .border_1()
                                    .border_color(rgb(colors.green))
                                    .text_size(px(crate::theme::scaled_ui(11.)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.green))
                                    .hover(|h| h.opacity(0.9))
                                    .on_click(cx.listener(|s, _, _, cx| s.set_ztk_compression(true, cx)))
                                    .child(icon(Glyph::Zap).size(px(11.5)))
                                    .child("Enable ztk compression"),
                            ),
                    )
                })
                .when(!ztk_installed, |s| {
                    s.child(
                        col()
                            .px(px(10.))
                            .py(px(8.))
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(crate::theme::scaled_ui(10.5)))
                                    .text_color(rgb(colors.muted))
                                    .child("Install ztk to compress shell tool output by 75%+."),
                            )
                            .child(
                                row()
                                    .id(ztk_copy_id.clone())
                                    .justify_center()
                                    .gap(px(6.))
                                    .h(px(25.))
                                    .rounded(px(colors.corner(6.)))
                                    .cursor_pointer()
                                    .bg(rgb(colors.hover))
                                    .border_1()
                                    .border_color(rgb(colors.border))
                                    .text_size(px(crate::theme::scaled_ui(11.)))
                                    .text_color(rgb(if ztk_copied { colors.green } else { colors.text }))
                                    .hover(|h| h.bg(rgb(colors.selected)))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(crate::ztk::INSTALL_COMMAND.to_string()));
                                        super::md::mark_copied(ztk_copy_id.clone(), cx);
                                    }))
                                    .child(icon(if ztk_copied { IconName::Check } else { IconName::Copy }).size(px(11.5)))
                                    .child(if ztk_copied { "Copied install command" } else { "Copy brew install command" }),
                            ),
                    )
                }),
        );

        // 4. Cross-thread audit history & Copy Report button
        let copied = self.audit_copied_at.is_some();
        let history_footer = col().px_3().pt_2().pb_2().child(
            col()
                .px(px(10.))
                .py(px(9.))
                .gap(px(6.))
                .rounded(px(colors.corner(9.)))
                .bg(rgb(card_bg))
                .border_1()
                .border_color(rgb(colors.row_border))
                .when(self.audit_history.audited_threads > 0, |s| {
                    let h = &self.audit_history;
                    let top_str = h
                        .top_skills
                        .iter()
                        .take(3)
                        .map(|(n, c)| format!("{n} ({c}×)"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    s.child(
                        row()
                            .justify_between()
                            .child(div().text_size(px(crate::theme::scaled_ui(11.5))).font_weight(FontWeight::SEMIBOLD).text_color(rgb(colors.text)).child("Saved Audit History"))
                            .child(div().text_size(px(crate::theme::scaled_ui(10.5))).text_color(rgb(colors.muted)).child(format!("{} threads", h.audited_threads))),
                    )
                    .child(
                        div()
                            .text_size(px(crate::theme::scaled_ui(10.5)))
                            .text_color(rgb(colors.quiet))
                            .child(format!(
                                "Avg ~{} used · ~{} tools · ~{} sys",
                                compact_tokens(h.avg_used_tokens),
                                compact_tokens(h.avg_tool_output_tokens),
                                compact_tokens(h.avg_system_tokens),
                            )),
                    )
                    .when(!top_str.is_empty(), |c| {
                        c.child(
                            div()
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .text_color(rgb(colors.muted))
                                .truncate()
                                .child(format!("Most loaded: {top_str}")),
                        )
                    })
                })
                .child(
                    row()
                        .id("copy-audit-report-btn")
                        .justify_center()
                        .gap(px(6.))
                        .h(px(26.))
                        .rounded(px(colors.corner(6.)))
                        .cursor_pointer()
                        .bg(rgb(if copied { colors.green_tint } else { colors.hover }))
                        .border_1()
                        .border_color(rgb(if copied { colors.green } else { colors.border }))
                        .text_size(px(crate::theme::scaled_ui(11.5)))
                        .text_color(rgb(if copied { colors.green } else { colors.text }))
                        .hover(|s| s.bg(rgb(colors.selected)))
                        .on_click(cx.listener(|s, _, _, cx| s.copy_context_audit(cx)))
                        .child(icon(if copied { IconName::Check } else { IconName::Copy }).size(px(12.)))
                        .child(if copied { "Copied audit report" } else { "Copy Markdown audit report" }),
                ),
        );

        let codebase_index = self.codebase_index_row(cx);
        col()
            .pb_3()
            .child(depletion_panel)
            .children(codebase_index)
            .children(insights_box)
            .child(ztk_card)
            .child(history_footer)
    }

    fn skills_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let Some(thread) = self.current_thread() else {
            return col();
        };
        let project = self.current_project();
        let agent_name = self
            .settings
            .agents
            .get(thread.agent)
            .map_or("", |a| a.name.as_str());
        let found = self
            .instructions
            .get(&project.path)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let all_skills = self
            .skills
            .get(&project.path)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let can_manage_future_skills = project.path.is_some()
            && self
                .settings
                .agents
                .get(thread.agent)
                .is_some_and(|agent| agent.uses_codex_adapter());
        let disabled_paths = self.disabled_project_skills();
        let audit = thread.context_audit(
            agent_name,
            found,
            all_skills,
            self.ztk_active_for(thread.agent),
        );
        let card_bg = blend(colors.background, colors.panel, 0.45);

        // Compact 2-column summary card for skills overhead.
        let summary_strip = col().px_3().pt_3().pb_1().child(
            div()
                .flex()
                .rounded(px(colors.corner(9.)))
                .bg(rgb(card_bg))
                .border_1()
                .border_color(rgb(colors.row_border))
                .overflow_hidden()
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .px(px(10.))
                        .py(px(8.))
                        .gap(px(2.))
                        .child(div().text_size(px(crate::theme::scaled_ui(10.5))).text_color(rgb(colors.muted)).child("Loaded"))
                        .child(
                            row()
                                .items_baseline()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(px(crate::theme::scaled_ui(15.)))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(if audit.loaded_skills.is_empty() { colors.quiet } else { colors.green }))
                                        .child(audit.loaded_skills.len().to_string()),
                                )
                                .child(
                                    div()
                                        .font_family(crate::theme::mono())
                                        .text_size(px(crate::theme::scaled_ui(10.5)))
                                        .text_color(rgb(colors.muted))
                                        .child(if audit.skills_loaded_tokens > 0 {
                                            format!("~{}", compact_tokens(audit.skills_loaded_tokens))
                                        } else {
                                            "in thread".into()
                                        }),
                                ),
                        ),
                )
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .px(px(10.))
                        .py(px(8.))
                        .gap(px(2.))
                        .border_l_1()
                        .border_color(rgb(colors.row_border))
                        .child(
                            div()
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .text_color(rgb(colors.muted))
                                .child("Catalog metadata"),
                        )
                        .child(
                            row()
                                .items_baseline()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(px(crate::theme::scaled_ui(15.)))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(colors.text))
                                        .child(format!("~{}", compact_tokens(audit.skills_frontmatter_tokens))),
                                )
                                .child(
                                    div()
                                        .text_size(px(crate::theme::scaled_ui(10.5)))
                                        .text_color(rgb(colors.quiet))
                                        .truncate()
                                        .child(format!("{} skills", audit.available_skills.len())),
                                ),
                        ),
                ),
        );

        // Loaded skills are history. Disabling one here changes future Codex
        // chats only; it never rewrites this thread's observed history.
        let mut loaded_rows = col();
        if audit.loaded_skills.is_empty() {
            loaded_rows = loaded_rows.child(
                div()
                    .px_3()
                    .py_1()
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.quiet))
                    .child("No skills loaded in this thread yet."),
            );
        } else {
            for (i, skill) in audit.loaded_skills.iter().enumerate() {
                let path = skill.path.clone();
                // Historical rows may name a file that no longer belongs to the
                // current catalog. Keep their open-file action, but only offer
                // future policy controls for a currently discovered path.
                let policy_path = path.as_ref().and_then(|path| {
                    audit
                        .available_skills
                        .iter()
                        .find(|available| available.path == *path)
                        .map(|available| available.path.clone())
                });
                let disabled = policy_path
                    .as_ref()
                    .is_some_and(|path| disabled_paths.contains(path));
                let detail = format!("{} · #{}", skill.via, skill.first_turn);
                let note = row()
                    .gap(px(6.))
                    .child(div().text_size(px(crate::theme::scaled_ui(10.5))).text_color(rgb(colors.green)).child(detail))
                    .child(
                        div()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(10.5)))
                            .text_color(rgb(colors.text))
                            .child(format!("~{}", compact_tokens(skill.est_tokens))),
                    );
                let skill_item = item(
                    colors,
                    icon(Glyph::Sparkle).text_color(rgb(colors.green)),
                    &skill.name,
                    note,
                )
                .flex_1()
                .min_w_0()
                .id(("loaded-skill", i))
                .debug_selector(|| "loaded-skill-row".into())
                .when(path.is_some(), |s| {
                    s.cursor_pointer().hover(|h| h.bg(rgb(colors.hover)))
                })
                .when_some(path, |s, p| {
                    s.on_click(cx.listener(move |s, _, _, cx| s.open(TabKind::File(p.clone()), cx)))
                });
                loaded_rows = loaded_rows.child(row().w_full().child(skill_item).when(
                    can_manage_future_skills && policy_path.is_some(),
                    |row| {
                        let path = policy_path.clone().unwrap();
                        row.child(
                            div()
                                .id(("loaded-skill-policy", i))
                                .debug_selector(|| "loaded-skill-policy".into())
                                .mr_2()
                                .px(px(6.))
                                .py(px(3.))
                                .rounded(px(colors.corner(5.)))
                                .cursor_pointer()
                                .text_size(px(crate::theme::scaled_ui(10.)))
                                .text_color(rgb(if disabled {
                                    colors.orange
                                } else {
                                    colors.muted
                                }))
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                .tooltip(move |w, cx| {
                                    Tooltip::new(if disabled {
                                        "Enable for future Codex chats in this project"
                                    } else {
                                        "Disable for future Codex chats in this project"
                                    })
                                    .build(w, cx)
                                })
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.toggle_skill_for_future(&path, !disabled, cx);
                                }))
                                .child(if disabled { "Enable" } else { "Disable" }),
                        )
                    },
                ));
            }
        }

        // Available Skills Catalog: raw disk metadata, not an observed request cost.
        const SKILLS_PREVIEW: usize = 12;
        let show_count = if self.skills_expanded { audit.available_skills.len() } else { SKILLS_PREVIEW.min(audit.available_skills.len()) };
        let mut catalog_rows = col();
        if audit.available_skills.is_empty() {
            catalog_rows = catalog_rows.child(
                div()
                    .px_3()
                    .py_1()
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.quiet))
                    .child("No local SKILL.md files found for this agent."),
            );
        } else {
            catalog_rows = catalog_rows.child(
                div()
                    .px_3()
                    .pb_1()
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .text_color(rgb(colors.quiet))
                    .child(format!(
                        "~{} estimated tokens in installed skill descriptions (catalog) · sorted heaviest first",
                        audit.skills_frontmatter_tokens
                    )),
            );
            for (i, skill) in audit.available_skills.iter().take(show_count).enumerate() {
                let is_loaded = audit.loaded_skills.iter().any(|l| l.name.eq_ignore_ascii_case(&skill.name));
                let path = skill.path.clone();
                let disabled = disabled_paths.contains(&path);
                let tip = if skill.description.is_empty() {
                    format!(
                        "{} ({}) · ~{} frontmatter · ~{} full body",
                        skill.name,
                        skill.scope,
                        compact_tokens(skill.frontmatter_tokens),
                        compact_tokens(skill.body_tokens)
                    )
                } else {
                    format!(
                        "{} ({}) · ~{} frontmatter · ~{} body — {}",
                        skill.name,
                        skill.scope,
                        compact_tokens(skill.frontmatter_tokens),
                        compact_tokens(skill.body_tokens),
                        skill.description
                    )
                };
                let short_scope = skill
                    .scope
                    .strip_prefix("global · ")
                    .unwrap_or(skill.scope);
                let note = row()
                    .gap(px(5.))
                    .child(div().text_size(px(crate::theme::scaled_ui(10.5))).text_color(rgb(colors.quiet)).child(short_scope))
                    .child(
                        div()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(10.5)))
                            .text_color(rgb(colors.muted))
                            .child(format!("~{}", compact_tokens(skill.frontmatter_tokens))),
                    );
                let open_path = path.clone();
                let skill_item = item(
                    colors,
                    icon(Glyph::Sparkle).text_color(rgb(if disabled {
                        colors.orange
                    } else if is_loaded {
                        colors.green
                    } else {
                        colors.quiet
                    })),
                    &skill.name,
                    note,
                )
                .flex_1()
                .min_w_0()
                .id(("avail-skill", i))
                .debug_selector(|| "catalog-skill-row".into())
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)))
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .on_click(
                    cx.listener(move |s, _, _, cx| s.open(TabKind::File(open_path.clone()), cx)),
                );
                catalog_rows = catalog_rows.child(row().w_full().child(skill_item).when(
                    can_manage_future_skills,
                    |row| {
                        let path = path.clone();
                        row.child(
                            div()
                                .id(("catalog-skill-policy", i))
                                .debug_selector(|| "catalog-skill-policy".into())
                                .mr_2()
                                .px(px(6.))
                                .py(px(3.))
                                .rounded(px(colors.corner(5.)))
                                .cursor_pointer()
                                .text_size(px(crate::theme::scaled_ui(10.)))
                                .text_color(rgb(if disabled {
                                    colors.orange
                                } else {
                                    colors.muted
                                }))
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                .tooltip(move |w, cx| {
                                    Tooltip::new(if disabled {
                                        "Enable for future Codex chats in this project"
                                    } else {
                                        "Disable for future Codex chats in this project"
                                    })
                                    .build(w, cx)
                                })
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.toggle_skill_for_future(&path, !disabled, cx);
                                }))
                                .child(if disabled { "Enable" } else { "Disable" }),
                        )
                    },
                ));
            }
            if audit.available_skills.len() > SKILLS_PREVIEW {
                let remaining = audit.available_skills.len() - SKILLS_PREVIEW;
                let expanded = self.skills_expanded;
                catalog_rows = catalog_rows.child(
                    row().px_3().pt_1().child(
                        div()
                            .id("toggle-skills-catalog")
                            .px(px(7.))
                            .py(px(3.))
                            .rounded(px(colors.corner(5.)))
                            .cursor_pointer()
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .text_color(rgb(colors.blue))
                            .hover(|s| s.bg(rgb(colors.hover)))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.skills_expanded = !s.skills_expanded;
                                cx.notify();
                            }))
                            .child(if expanded {
                                "Show fewer".into()
                            } else {
                                format!("Show all {} skills (+{remaining})", audit.available_skills.len())
                            }),
                    ),
                );
            }
        }

        let measurement = if can_manage_future_skills && !disabled_paths.is_empty() {
            let measurement_key = self.measurement_key();
            let measurement_is_current =
                self.skill_measurement_key.as_ref() == measurement_key.as_ref();
            let state = if measurement_is_current {
                &self.skill_measurement
            } else {
                &skill_usage::MeasurementState::Idle
            };
            let body = match state {
                skill_usage::MeasurementState::Idle if measurement_key.is_none() => "Unavailable until Codex reports the selected model and effort.".into(),
                skill_usage::MeasurementState::Idle => "Compares two short Codex prompts using their reported input.".into(),
                skill_usage::MeasurementState::Running { .. } => "Comparing two short Codex prompts… tool actions, permissions, questions, missing usage, and timeout invalidate the result.".into(),
                skill_usage::MeasurementState::Result(comparison) => {
                    let observed = match comparison.impact {
                        skill_usage::InputImpact::Lower(delta) => format!("Observed lower input by {delta}"),
                        skill_usage::InputImpact::Higher(delta) => format!("Observed higher input by {delta}"),
                        skill_usage::InputImpact::Equal => "Observed equal input".into(),
                    };
                    format!("{observed}: baseline {} · excluded {} (input + cache read + cache write)", comparison.baseline.input, comparison.changed.input)
                }
                skill_usage::MeasurementState::Failed(error) => error.message(),
            };
            let running = matches!(state, skill_usage::MeasurementState::Running { .. });
            col()
                .mx_3()
                .mt_2()
                .p_2()
                .gap(px(6.))
                .rounded(px(colors.corner(8.)))
                .bg(rgb(card_bg))
                .border_1()
                .border_color(rgb(colors.row_border))
                .child(
                    div()
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text))
                        .child("Observed input impact"),
                )
                .child(
                    div()
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .text_color(rgb(colors.muted))
                        .child(body),
                )
                .child(
                    div()
                        .id("measure-skill-input-impact")
                        .debug_selector(|| "measure-skill-input-impact".into())
                        .px(px(7.))
                        .py(px(4.))
                        .rounded(px(colors.corner(5.)))
                        .cursor_pointer()
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .text_color(rgb(if running || measurement_key.is_none() {
                            colors.quiet
                        } else {
                            colors.blue
                        }))
                        .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                        .when(!running && measurement_key.is_some(), |button| {
                            button.on_click(
                                cx.listener(|s, _, _, cx| s.measure_skill_input_impact(cx)),
                            )
                        })
                        .child(if running {
                            "Measuring…"
                        } else if measurement_key.is_none() {
                            "Unavailable"
                        } else if matches!(state, skill_usage::MeasurementState::Failed(_)) {
                            "Retry input impact"
                        } else {
                            "Measure input impact"
                        }),
                )
        } else {
            col()
        };

        // Compact Skill Profiles preset selector (shown for project folders).
        let profiles_row = project.path.as_ref().map(|_| {
            let active_profile = if disabled_paths.is_empty() {
                Some(SkillProfile::All)
            } else {
                SkillProfile::ALL.into_iter().skip(1).find(|profile| {
                    audit.available_skills.iter().all(|skill| {
                        disabled_paths.contains(&skill.path)
                            == !profile.matches(&skill.name, &skill.description)
                    }) && disabled_paths
                        .iter()
                        .all(|path| audit.available_skills.iter().any(|s| &s.path == path))
                })
            };
            let enabled_count = audit
                .available_skills
                .iter()
                .filter(|skill| !disabled_paths.contains(&skill.path))
                .count();
            let mut pills = div().flex().flex_wrap().gap(px(4.));
            for (i, profile) in SkillProfile::ALL.into_iter().enumerate() {
                let is_active = active_profile == Some(profile);
                let tip = match profile {
                    SkillProfile::All => "Enable all discovered skills for future threads",
                    SkillProfile::Frontend => "Keep UI, design, animation, and browser skills",
                    SkillProfile::Rust => "Keep Rust, Cargo, GPUI, perf, and debug skills",
                    SkillProfile::Review => "Keep review, audit, security, and test skills",
                    SkillProfile::Minimal => "Keep only core universal skills (git, test, debug, ztk)",
                };
                pills = pills.child(
                    div()
                        .id(("skill-profile", i))
                        .debug_selector(move || {
                            format!("skill-profile-{}", profile.label().to_lowercase())
                        })
                        .px(px(7.))
                        .py(px(3.))
                        .rounded(px(colors.corner(5.)))
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgb(if is_active { colors.blue } else { colors.border }))
                        .bg(rgb(if is_active { colors.blue_tint } else { colors.hover }))
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .font_weight(if is_active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(rgb(if is_active { colors.blue } else { colors.muted }))
                        .hover(move |s| {
                            if is_active {
                                s
                            } else {
                                s.bg(rgb(colors.selected)).text_color(rgb(colors.text))
                            }
                        })
                        .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.apply_skill_profile_preset(profile, cx);
                        }))
                        .child(profile.label()),
                );
            }
            col().px_3().pt_2().pb_1().child(
                col()
                    .px(px(10.))
                    .py(px(8.))
                    .gap(px(6.))
                    .rounded(px(colors.corner(9.)))
                    .bg(rgb(card_bg))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .child(
                        row()
                            .justify_between()
                            .items_baseline()
                            .child(
                                div()
                                    .text_size(px(crate::theme::scaled_ui(11.)))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(colors.text))
                                    .child("Skill Profiles"),
                            )
                            .when(!audit.available_skills.is_empty(), |r| {
                                r.child(
                                    div()
                                        .font_family(crate::theme::mono())
                                        .text_size(px(crate::theme::scaled_ui(10.)))
                                        .text_color(rgb(colors.quiet))
                                        .child(format!(
                                            "{enabled_count}/{} enabled",
                                            audit.available_skills.len()
                                        )),
                                )
                            }),
                    )
                    .child(pills),
            )
        });

        let sticky_header = col()
            .flex_shrink_0()
            .pb_2()
            .bg(colors.shell_bg())
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .child(summary_strip)
            .children(profiles_row);

        let list = col()
            .pb_3()
            .child(measurement)
            .child(section(
                colors,
                "Loaded in thread (history)",
                Some(audit.loaded_skills.len()),
            ))
            .child(loaded_rows)
            .child(section(colors, "Available skills", Some(audit.available_skills.len())))
            .child(catalog_rows);

        col()
            .size_full()
            .flex_1()
            .min_h_0()
            .child(sticky_header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("side-page")
                            .debug_selector(|| "side-page".into())
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.side_scroll)
                            .child(list),
                    )
                    .slim_vertical_scrollbar(&self.side_scroll),
            )
    }

    /// The rows under `dir`, walking into every open folder.
    fn tree_rows(&self, dir: &Path, depth: usize, out: &mut Vec<(usize, Entry)>) {
        for entry in self.listings.get(dir).into_iter().flatten() {
            out.push((depth, entry.clone()));
            if entry.dir && self.expanded.contains(&entry.path) {
                self.tree_rows(&entry.path, depth + 1, out);
            }
        }
    }

    fn files_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let roots = self.current_project().roots();
        if roots.is_empty() {
            return empty(
                colors,
                Glyph::Files,
                "No folder",
                "Chats aren't tied to a project. Add one from Projects to browse its files.",
            )
            .h(px(220.));
        }
        let open = match &self.tabs[self.active].kind {
            TabKind::File(path) => Some(path.clone()),
            _ => None,
        };
        // Git's view of every folder in the project, by absolute path. Files the
        // agent edited outside any repository count as modified.
        let mut changed: HashMap<PathBuf, u8> = HashMap::new();
        for root in &roots {
            if let Some(Ok(snapshot)) = self.git_snapshots.get(root) {
                for e in &snapshot.entries {
                    let status = if e.unstaged() { e.status(false) } else { e.status(true) };
                    changed.insert(snapshot.root.join(&e.path), status);
                }
            }
        }
        if let Some(thread) = self.current_thread() {
            for change in thread.changes() {
                changed.entry(change.path).or_insert(if change.old.is_none() { b'A' } else { b'M' });
            }
        }
        // A folder shows the weightiest change anywhere beneath it.
        let inside = |folder: &Path| {
            changed.iter().filter(|(p, _)| p.starts_with(folder) && p.as_path() != folder).map(|(_, s)| *s).max_by_key(|s| weight(*s))
        };
        let mut rows = Vec::new();
        if let [root] = roots.as_slice() {
            self.tree_rows(root, 0, &mut rows);
        } else {
            // Several folders: each is a top-level folder of its own.
            for root in &roots {
                let name = crate::model::folder_name(root);
                rows.push((0, Entry { name: name.into(), path: root.clone(), dir: true, ignored: false }));
                if self.expanded.contains(root) {
                    self.tree_rows(root, 1, &mut rows);
                }
            }
        }
        let mut list = col().py_1();
        for (i, (depth, entry)) in rows.into_iter().enumerate() {
            let expanded = self.expanded.contains(&entry.path);
            let active = open.as_ref() == Some(&entry.path);
            let status = if entry.dir { inside(&entry.path) } else { changed.get(&entry.path).copied() };
            let mark = status.map(|s| change_mark(colors, s));
            let (path, dir) = (entry.path.clone(), entry.dir);
            list = list.child(
                row()
                    .id(("node", i))
                    .debug_selector({
                        let name = entry.name.clone();
                        move || format!("file-row:{name}")
                    })
                    .h(px(26.))
                    .mx_1()
                    .pl(px(8. + depth as f32 * 14.))
                    .pr_2()
                    .gap(px(6.))
                    .rounded(px(colors.corner(5.)))
                    .cursor_pointer()
                    .when(active, |s| s.bg(rgb(colors.selected)))
                    .when(!active, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                    // What git ignores fades back, unless it's the file open.
                    .when(entry.ignored && !active, |s| s.opacity(0.45))
                    .child(if dir {
                        icon(if expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                            .size(px(12.))
                            .text_color(rgb(colors.quiet))
                            .into_any_element()
                    } else {
                        div().w(px(12.)).flex_shrink_0().into_any_element()
                    })
                    .child(if dir {
                        icon(if expanded { IconName::FolderOpen } else { IconName::Folder }).text_color(rgb(colors.muted))
                    } else {
                        let (glyph, tint) = super::file_kind::file_kind(&entry.path);
                        icon(Icon::empty().path(glyph)).text_color(rgb(tint.color(colors)))
                    })
                    .child(one_line(entry.name.clone(), 18.).flex_1().min_w_0().when_some(mark, |s, (_, hue)| s.text_color(rgb(hue))))
                    .when_some(mark, |s, (letter, hue)| {
                        s.child(if dir {
                            // Folders get a dot: the letters are for the files inside.
                            div().size(px(6.)).mr(px(3.)).flex_shrink_0().rounded_full().bg(rgb(hue)).into_any_element()
                        } else {
                            div()
                                .w(px(12.))
                                .flex_shrink_0()
                                .text_center()
                                .font_family(mono())
                                .text_size(px(crate::theme::scaled_mono(11.)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(hue))
                                .child(letter.to_string())
                                .into_any_element()
                        })
                    })
                    .on_mouse_down(MouseButton::Right, {
                        let path = path.clone();
                        cx.listener(move |s, e: &MouseDownEvent, window, cx| s.file_menu(path.clone(), dir, e.position, window, cx))
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if dir {
                            s.toggle_folder(&path, cx)
                        } else {
                            s.open(TabKind::File(path.clone()), cx)
                        }
                    })),
            );
        }
        list
    }

    pub(super) fn side_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let changes_count = self.git_snapshot().map_or(0, |s| s.entries.len());
        let has_changes = changes_count > 0;
        let needs_audit = matches!(self.side, Side::Budget | Side::Skills | Side::Context);
        let (loaded_skills_count, context_pct) = self.current_thread().map_or((0, None), |thread| {
            if needs_audit {
                let project = self.current_project();
                let agent_name = self.settings.agents.get(thread.agent).map_or("", |a| a.name.as_str());
                let found = self.instructions.get(&project.path).map(Vec::as_slice).unwrap_or(&[]);
                let skills = self.skills.get(&project.path).map(Vec::as_slice).unwrap_or(&[]);
                let audit = thread.context_audit(agent_name, found, skills, self.ztk_active_for(thread.agent));
                let pct = (audit.window_size > 0 && audit.used_tokens > 0).then(|| {
                    ((audit.used_tokens as f64 / audit.window_size as f64) * 100.0)
                        .min(100.0)
                        .round() as u32
                });
                (audit.loaded_skills.len(), pct)
            } else {
                let pct = thread.usage.and_then(|(used_tokens, window_size)| {
                    (window_size > 0 && used_tokens > 0).then(|| {
                        ((used_tokens as f64 / window_size as f64) * 100.0)
                            .min(100.0)
                            .round() as u32
                    })
                });
                (0, pct)
            }
        });
        let has_loaded_skills = loaded_skills_count > 0;
        let companion_count = self.current_project().folders.len();
        let has_companions = companion_count > 0;
        let copied_audit = self.audit_copied_at.is_some();

        let active_pill_bg = if colors.dark { colors.selected } else { colors.background };
        let mut pill_track = row()
            .flex_1()
            .min_w_0()
            .items_center()
            .p(px(3.))
            .gap(px(2.))
            .rounded(px(colors.corner(10.)))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.row_border))
            .overflow_hidden();

        for (i, side) in Side::ALL.into_iter().enumerate() {
            let active = self.side == side;
            let badge: Option<(String, u32, u32)> = match side {
                Side::Changes if has_changes => {
                    Some((changes_count.to_string(), colors.amber_tint, colors.amber))
                }
                Side::Skills if has_loaded_skills => {
                    Some((loaded_skills_count.to_string(), colors.green_tint, colors.green))
                }
                Side::Budget | Side::Context => {
                    context_pct.map(|pct| (format!("{pct}%"), colors.hover, colors.muted))
                }
                Side::Companions if has_companions => Some((
                    format!("{companion_count}/{}", crate::companion::MAX_COMPANION_REPOS),
                    colors.blue_tint,
                    colors.blue,
                )),
                _ => None,
            };
            let tip = match side {
                Side::Changes if has_changes => {
                    format!("{} ({changes_count}) · ⌘ {}", side.title(), i + 1)
                }
                Side::Skills if has_loaded_skills => {
                    format!("{} ({loaded_skills_count}) · ⌘ {}", side.title(), i + 1)
                }
                Side::Budget | Side::Context => match context_pct {
                    Some(pct) => format!("{} ({pct}%) · ⌘ {}", side.title(), i + 1),
                    None => format!("{} · ⌘ {}", side.title(), i + 1),
                },
                Side::Companions => format!(
                    "Companion Repos ({companion_count}/{}) · ⌘ {}",
                    crate::companion::MAX_COMPANION_REPOS,
                    i + 1
                ),
                _ => format!("{} · ⌘ {}", side.title(), i + 1),
            };
            let budget_ring = (side == Side::Budget)
                .then_some(context_pct)
                .flatten()
                .map(|pct| budget_tint_color(colors, pct));
            let tab = if active {
                row()
                    .id(("side-tab", i))
                    .debug_selector(move || format!("side-tab-{}", side.title().to_lowercase()))
                    .h(px(26.))
                    .px(px(7.))
                    .gap(px(5.))
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .rounded(px(colors.corner(8.)))
                    .cursor_pointer()
                    .bg(rgb(active_pill_bg))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .when(!colors.is_opencode(), |s| s.shadow_sm())
                    .child(
                        icon(side_glyph(side))
                            .size(px(15.))
                            .flex_shrink_0()
                            .text_color(rgb(colors.blue)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text))
                            .child(side.title()),
                    )
                    .when_some(badge, |s, (text, bg, fg)| {
                        s.child(
                            row()
                                .h(px(16.))
                                .px(px(5.))
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(rgb(bg))
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(9.5)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(fg))
                                .child(text),
                        )
                    })
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.side = side;
                        cx.notify();
                    }))
            } else {
                row()
                    .id(("side-tab", i))
                    .debug_selector(move || format!("side-tab-{}", side.title().to_lowercase()))
                    .relative()
                    .size(px(26.))
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .rounded(px(colors.corner(7.)))
                    .cursor_pointer()
                    .text_color(rgb(colors.muted))
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .child(icon(side_glyph(side)).size(px(16.)).flex_shrink_0())
                    .when(side == Side::Changes && has_changes, |s| {
                        // The repository has staged or unstaged changes.
                        s.child(
                            div()
                                .absolute()
                                .top(px(3.))
                                .right(px(3.))
                                .size(px(5.))
                                .rounded_full()
                                .bg(rgb(colors.amber)),
                        )
                    })
                    .when(side == Side::Skills && has_loaded_skills, |s| {
                        // At least one skill is actively loaded in this thread.
                        s.child(
                            div()
                                .absolute()
                                .top(px(3.))
                                .right(px(3.))
                                .size(px(5.))
                                .rounded_full()
                                .bg(rgb(colors.green)),
                        )
                    })
                    .when(side == Side::Companions && has_companions, |s| {
                        // At least one companion repository is linked to this project.
                        s.child(
                            div()
                                .absolute()
                                .top(px(3.))
                                .right(px(3.))
                                .size(px(5.))
                                .rounded_full()
                                .bg(rgb(colors.blue)),
                        )
                    })
                    .when_some(budget_ring, |s, ring_color| {
                        // Context window utilization ring on the inactive Budget tab.
                        s.child(
                            div()
                                .absolute()
                                .top(px(3.))
                                .right(px(3.))
                                .size(px(6.))
                                .rounded_full()
                                .border_1()
                                .border_color(rgb(ring_color)),
                        )
                    })
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.side = side;
                        cx.notify();
                    }))
            };
            pill_track = pill_track.child(tab);
        }

        let action_slot = if (self.side == Side::Context || self.side == Side::Budget)
            && self.current_thread().is_some()
        {
            Some(
                compact_icon_button(
                    colors,
                    "copy-context-audit",
                    if copied_audit { IconName::Check } else { IconName::Copy },
                    if copied_audit { "Copied audit report" } else { "Copy context & skills audit report" },
                )
                .on_click(cx.listener(|s, _, _, cx| s.copy_context_audit(cx)))
                .into_any_element(),
            )
        } else if self.side == Side::Files && !self.current_project().roots().is_empty() {
            Some(
                compact_icon_button(
                    colors,
                    "find-in-files",
                    IconName::Search,
                    "Go to file · ⌘ ⇧ O",
                )
                .on_click(cx.listener(|s, _, window, cx| s.open_file_find(window, cx)))
                .into_any_element(),
            )
        } else {
            None
        };

        let strip = row()
            .flex_shrink_0()
            .px_2()
            .py(px(7.))
            .gap(px(6.))
            .items_center()
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .child(pill_track)
            .child(
                row()
                    .w(px(26.))
                    .h(px(26.))
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .children(action_slot),
            );
        let finding = self.side == Side::Files && self.file_find_open;
        // Changes and Skills own their own scroll regions (Skills keeps its
        // summary and profile bar sticky). Context, Files, and Budget share this
        // panel's page scroll and the file-finder replacement view.
        let body = if self.side == Side::Changes {
            self.changes_page(cx).into_any_element()
        } else if self.side == Side::Skills {
            self.skills_page(cx).into_any_element()
        } else if finding && !self.file_find.read(cx).value().trim().is_empty() {
            self.file_results(cx)
        } else {
            let page = match self.side {
                Side::Context => self.context_page(cx),
                Side::Changes | Side::Skills => unreachable!("handled above"),
                Side::Files => self.files_page(cx),
                Side::Budget => self.budget_page(cx),
                Side::Companions => self.companions_page(cx),
            };
            div()
                .relative()
                .size_full()
                .flex_1()
                .min_h_0()
                .child(div().id("side-page").size_full().overflow_y_scroll().track_scroll(&self.side_scroll).child(page))
                .slim_vertical_scrollbar(&self.side_scroll)
                .into_any_element()
        };
        let animated_body = crate::motion::entrance_fill(
            ("side-body", self.side as usize),
            true,
            crate::motion::Surface::TabSwitch,
            body,
        );
        col()
            .size_full()
            .bg(colors.shell_bg())
            .border_l_1()
            .border_color(rgb(colors.border))
            .overflow_hidden()
            .child(strip)
            .when(finding, |s| s.child(self.file_find_box(colors, cx)))
            .child(col().flex_1().min_h_0().child(animated_body))
            .into_any_element()
    }
}

/// Semantic utilization color for the Budget tab's ring indicator.
fn budget_tint_color(colors: Palette, pct: u32) -> u32 {
    if pct >= 85 {
        colors.red
    } else if pct >= 70 {
        colors.amber
    } else {
        colors.blue
    }
}

/// Mixes two `0xRRGGBB` colors, `t` of the way from `from` to `to`.
pub(super) fn blend(from: u32, to: u32, t: f32) -> u32 {
    let t = t.clamp(0., 1.);
    let channel = |shift: u32| {
        let a = ((from >> shift) & 0xff) as f32;
        let b = ((to >> shift) & 0xff) as f32;
        ((a + (b - a) * t).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// Concise warning message when a single tool call exceeds 20,000 tokens or
/// context usage reaches 70% of the window, suggesting a fresh-thread handoff.
fn bloat_guard_warning(audit: &crate::model::ContextAudit) -> Option<String> {
    let high_usage =
        audit.window_size > 0 && audit.used_tokens.saturating_mul(10) >= audit.window_size.saturating_mul(7);
    let huge_tool = audit.largest_tool_tokens >= 20_000;
    if !high_usage && !huge_tool {
        return None;
    }
    if huge_tool && high_usage {
        let pct = (audit.used_tokens as f64 / audit.window_size as f64 * 100.0).min(100.0);
        Some(format!(
            "Context {pct:.0}% full · ~{} tool output — hand off",
            compact_tokens(audit.largest_tool_tokens),
        ))
    } else if huge_tool {
        Some(format!(
            "~{} single tool output — consider a handoff",
            compact_tokens(audit.largest_tool_tokens),
        ))
    } else {
        let pct = (audit.used_tokens as f64 / audit.window_size as f64 * 100.0).min(100.0);
        Some(format!("Context {pct:.0}% full — hand off soon"))
    }
}

#[cfg(test)]
mod tests {
    use super::{bloat_guard_warning, budget_tint_color};
    use crate::model::ContextAudit;
    use crate::theme::Palette;

    #[test]
    fn budget_tint_color_matches_unified_thresholds() {
        let colors = Palette::dark(Default::default());
        assert_eq!(budget_tint_color(colors, 69), colors.blue);
        assert_eq!(budget_tint_color(colors, 70), colors.amber);
        assert_eq!(budget_tint_color(colors, 84), colors.amber);
        assert_eq!(budget_tint_color(colors, 85), colors.red);
    }

    #[test]
    fn bloat_guard_warning_triggers_on_large_tool_or_70_percent_usage() {
        let normal = ContextAudit {
            used_tokens: 100_000,
            window_size: 200_000,
            largest_tool_tokens: 19_999,
            ..Default::default()
        };
        assert_eq!(bloat_guard_warning(&normal), None);

        let tool_only = ContextAudit {
            used_tokens: 50_000,
            window_size: 200_000,
            largest_tool_tokens: 24_000,
            ..Default::default()
        };
        let msg = bloat_guard_warning(&tool_only).expect("huge tool triggers warning");
        assert!(msg.contains("24.0K") && msg.contains("handoff"));

        let usage_only = ContextAudit {
            used_tokens: 140_000,
            window_size: 200_000,
            largest_tool_tokens: 2_000,
            ..Default::default()
        };
        let msg = bloat_guard_warning(&usage_only).expect("70% usage triggers warning");
        assert!(msg.contains("70%") && msg.contains("hand off"));

        let both = ContextAudit {
            used_tokens: 185_000,
            window_size: 258_000,
            largest_tool_tokens: 30_000,
            ..Default::default()
        };
        let msg = bloat_guard_warning(&both).expect("both conditions trigger warning");
        assert!(msg.contains("72%") && msg.contains("30.0K") && msg.contains("hand off"));
    }
}
