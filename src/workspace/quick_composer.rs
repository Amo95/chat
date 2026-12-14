// Adapted from Monocode quick_composer.rs (MIT)
//! Spotlight-style Quick Composer floating panel: opens via shortcut, ⌘K launcher,
//! or menu bar, preserves its draft across dismiss, lets the user pick a project
//! and agent, and submits a prompt into a new thread in the main workspace.

use super::{ui::*, *};
use crate::icons::Glyph;
use gpui_component::{
    IconName, Root,
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement,
    tooltip::Tooltip,
};

pub(crate) const WIDTH: f32 = 680.;
pub(crate) const INITIAL_HEIGHT: f32 = 156.;
const PICKER_HEIGHT: f32 = 340.;
/// Down from the top of the screen's work area, like Spotlight.
pub(crate) const TOP_FRACTION: f32 = 0.22;
const RADIUS: f32 = 16.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuickProject {
    pub index: usize,
    pub id: u64,
    pub name: String,
    pub path_label: Option<String>,
    pub emoji: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuickAgent {
    pub index: usize,
    pub name: String,
    pub model_hint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuickLaunch {
    pub project_id: u64,
    pub agent_index: usize,
    pub prompt: String,
    pub foreground: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuickPicker {
    Project,
    Agent,
}

/// Pure, testable state for the Quick Composer: draft persistence across dismiss,
/// project/agent selection, filtering, and launch construction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct QuickComposerState {
    pub draft: String,
    pub project_id: u64,
    pub agent_index: usize,
    pub picker: Option<QuickPicker>,
    pub query: String,
    pub highlight: usize,
}

impl QuickComposerState {
    pub fn new(project_id: u64, agent_index: usize) -> Self {
        Self {
            draft: String::new(),
            project_id,
            agent_index,
            picker: None,
            query: String::new(),
            highlight: 0,
        }
    }

    /// Re-sync available projects and agents when re-opening after a dismiss.
    /// Keeps the draft intact and preserves the previously chosen project/agent
    /// when still valid; otherwise falls back to the workspace defaults.
    pub fn reopen(
        &mut self,
        projects: &[QuickProject],
        fallback_project_id: u64,
        agents: &[QuickAgent],
        fallback_agent: usize,
    ) {
        if !projects.iter().any(|p| p.id == self.project_id) {
            self.project_id = projects
                .iter()
                .find(|p| p.id == fallback_project_id)
                .or_else(|| projects.first())
                .map(|p| p.id)
                .unwrap_or(0);
        }
        if !agents.iter().any(|a| a.index == self.agent_index) {
            self.agent_index = agents
                .iter()
                .find(|a| a.index == fallback_agent)
                .or_else(|| agents.first())
                .map(|a| a.index)
                .unwrap_or(0);
        }
        self.picker = None;
        self.query.clear();
        self.highlight = 0;
    }

    pub fn filter_projects<'a>(&self, projects: &'a [QuickProject]) -> Vec<&'a QuickProject> {
        let q = self.query.trim().to_lowercase();
        if q.is_empty() {
            return projects.iter().collect();
        }
        projects
            .iter()
            .filter(|p| {
                p.name.to_lowercase().contains(&q)
                    || p.path_label
                        .as_deref()
                        .is_some_and(|path| path.to_lowercase().contains(&q))
            })
            .collect()
    }

    pub fn step_highlight(&mut self, delta: isize, count: usize) {
        if count == 0 {
            self.highlight = 0;
            return;
        }
        let current = self.highlight.min(count - 1) as isize;
        self.highlight = (current + delta).rem_euclid(count as isize) as usize;
    }

    pub fn can_submit(&self, projects: &[QuickProject]) -> bool {
        !self.draft.trim().is_empty() && projects.iter().any(|p| p.id == self.project_id)
    }

    pub fn build_launch(&self, projects: &[QuickProject], foreground: bool) -> Option<QuickLaunch> {
        if !self.can_submit(projects) {
            return None;
        }
        Some(QuickLaunch {
            project_id: self.project_id,
            agent_index: self.agent_index,
            prompt: self.draft.trim().to_string(),
            foreground,
        })
    }

    pub fn clear_after_submit(&mut self) {
        self.draft.clear();
        self.picker = None;
        self.query.clear();
        self.highlight = 0;
    }
}

#[derive(Clone, Debug)]
pub(crate) enum QuickComposerEvent {
    DraftChanged(String),
    SelectionChanged {
        project_id: u64,
        agent_index: usize,
    },
    Submitted(QuickLaunch),
    Dismissed {
        draft: String,
        project_id: u64,
        agent_index: usize,
    },
}

#[derive(Default)]
pub(crate) struct QuickComposerController {
    pub window: Option<WindowHandle<Root>>,
    pub view: Option<Entity<QuickComposer>>,
    pub saved: QuickComposerState,
    pub initialized: bool,
    pub _events: Option<Subscription>,
}

pub(crate) struct QuickComposer {
    focus: FocusHandle,
    input: Entity<InputState>,
    query: Entity<InputState>,
    picker_scroll: ScrollHandle,
    projects: Vec<QuickProject>,
    agents: Vec<QuickAgent>,
    state: QuickComposerState,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<QuickComposerEvent> for QuickComposer {}

impl QuickComposer {
    pub fn new(
        projects: Vec<QuickProject>,
        agents: Vec<QuickAgent>,
        state: QuickComposerState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = Self::placeholder_for(&projects, &agents, &state);
        let initial_draft = state.draft.clone();
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx)
                .multi_line(true)
                .auto_grow(2, 9)
                .placeholder(placeholder);
            if !initial_draft.is_empty() {
                input.set_value(&initial_draft, window, cx);
            }
            input
        });
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Find a project…"));

        let sub_input = cx.subscribe(&input, |this, input, e: &InputEvent, cx| {
            if let InputEvent::Change = e {
                let text = input.read(cx).value().to_string();
                this.state.draft = text.clone();
                cx.emit(QuickComposerEvent::DraftChanged(text));
                cx.notify();
            }
        });
        let sub_query = cx.subscribe(&query, |this, query, e: &InputEvent, cx| {
            if let InputEvent::Change = e {
                this.state.query = query.read(cx).value().to_string();
                this.state.highlight = 0;
                this.picker_scroll.scroll_to_item(0);
                cx.notify();
            }
        });

        Self {
            focus: cx.focus_handle(),
            input,
            query,
            picker_scroll: ScrollHandle::new(),
            projects,
            agents,
            state,
            _subscriptions: vec![sub_input, sub_query],
        }
    }

    fn placeholder_for(
        projects: &[QuickProject],
        agents: &[QuickAgent],
        state: &QuickComposerState,
    ) -> String {
        let project = projects
            .iter()
            .find(|p| p.id == state.project_id)
            .map(|p| p.name.as_str());
        let agent = agents
            .iter()
            .find(|a| a.index == state.agent_index)
            .map(|a| a.name.as_str())
            .unwrap_or("Agent");
        match project {
            Some(name) => format!("Start a {agent} thread in {name}…"),
            None => "Open a project in Chat first".to_string(),
        }
    }

    fn update_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = Self::placeholder_for(&self.projects, &self.agents, &self.state);
        self.input.update(cx, |input, cx| {
            input.set_placeholder(text, window, cx);
        });
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
        window.activate_window();
    }

    fn sync_window_height(&self, window: &mut Window) {
        let height = if self.state.picker.is_some() {
            PICKER_HEIGHT
        } else {
            INITIAL_HEIGHT
        };
        window.resize(size(px(WIDTH), px(height)));
    }

    fn toggle_picker(&mut self, picker: QuickPicker, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.picker == Some(picker) {
            self.close_picker(window, cx);
            return;
        }
        self.state.picker = Some(picker);
        self.state.query.clear();
        match picker {
            QuickPicker::Project => {
                self.query.update(cx, |q, cx| q.set_value("", window, cx));
                self.state.highlight = self
                    .projects
                    .iter()
                    .position(|p| p.id == self.state.project_id)
                    .unwrap_or(0);
                self.query.update(cx, |q, cx| q.focus(window, cx));
            }
            QuickPicker::Agent => {
                self.state.highlight = self
                    .agents
                    .iter()
                    .position(|a| a.index == self.state.agent_index)
                    .unwrap_or(0);
                window.focus(&self.focus);
            }
        }
        self.sync_window_height(window);
        cx.notify();
    }

    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.picker = None;
        self.state.query.clear();
        self.sync_window_height(window);
        self.input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn select_project(&mut self, project_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.state.project_id = project_id;
        cx.emit(QuickComposerEvent::SelectionChanged {
            project_id: self.state.project_id,
            agent_index: self.state.agent_index,
        });
        self.update_placeholder(window, cx);
        self.close_picker(window, cx);
    }

    fn select_agent(&mut self, agent_index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.state.agent_index = agent_index;
        cx.emit(QuickComposerEvent::SelectionChanged {
            project_id: self.state.project_id,
            agent_index: self.state.agent_index,
        });
        self.update_placeholder(window, cx);
        self.close_picker(window, cx);
    }

    fn step_picker(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = match self.state.picker {
            Some(QuickPicker::Project) => self.state.filter_projects(&self.projects).len(),
            Some(QuickPicker::Agent) => self.agents.len(),
            None => return,
        };
        self.state.step_highlight(delta, count);
        self.picker_scroll.scroll_to_item(self.state.highlight);
        cx.stop_propagation();
        cx.notify();
    }

    fn accept_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.state.picker {
            Some(QuickPicker::Project) => {
                let filtered = self.state.filter_projects(&self.projects);
                if let Some(proj) = filtered.get(self.state.highlight.min(filtered.len().saturating_sub(1))) {
                    let id = proj.id;
                    self.select_project(id, window, cx);
                }
                cx.stop_propagation();
            }
            Some(QuickPicker::Agent) => {
                if let Some(agent) = self.agents.get(self.state.highlight.min(self.agents.len().saturating_sub(1))) {
                    let index = agent.index;
                    self.select_agent(index, window, cx);
                }
                cx.stop_propagation();
            }
            None => {}
        }
    }

    fn handle_dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.picker.is_some() {
            self.close_picker(window, cx);
            cx.stop_propagation();
            return;
        }
        let draft = self.input.read(cx).value().to_string();
        self.state.draft = draft.clone();
        cx.emit(QuickComposerEvent::Dismissed {
            draft,
            project_id: self.state.project_id,
            agent_index: self.state.agent_index,
        });
        cx.stop_propagation();
    }

    fn submit(&mut self, foreground: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.picker.is_some() {
            self.accept_picker(window, cx);
            return;
        }
        self.state.draft = self.input.read(cx).value().to_string();
        let Some(launch) = self.state.build_launch(&self.projects, foreground) else {
            self.input.update(cx, |input, cx| input.focus(window, cx));
            return;
        };
        self.state.clear_after_submit();
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        cx.emit(QuickComposerEvent::Submitted(launch));
        cx.stop_propagation();
    }

    fn current_project(&self) -> Option<&QuickProject> {
        self.projects.iter().find(|p| p.id == self.state.project_id)
    }

    fn current_agent(&self) -> Option<&QuickAgent> {
        self.agents.iter().find(|a| a.index == self.state.agent_index)
    }

    fn render_picker(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        let Some(picker) = self.state.picker else {
            return div();
        };
        let mut container = col()
            .flex_1()
            .min_h_0()
            .border_t_1()
            .border_color(rgb(colors.border));

        match picker {
            QuickPicker::Project => {
                let filtered = self.state.filter_projects(&self.projects);
                let active = self.state.highlight.min(filtered.len().saturating_sub(1));
                container = container.child(
                    row()
                        .flex_shrink_0()
                        .h(px(36.))
                        .px_3()
                        .border_b_1()
                        .border_color(rgb(colors.border))
                        .key_context("QuickComposerPicker")
                        .child(
                            Input::new(&self.query)
                                .flex_1()
                                .appearance(false)
                                .prefix(icon(IconName::Search).text_color(rgb(colors.muted))),
                        ),
                );
                let mut list = col()
                    .id("quick-project-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.picker_scroll)
                    .p(px(6.))
                    .gap(px(2.));
                if filtered.is_empty() {
                    list = list.child(
                        div()
                            .px_3()
                            .py_2()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .text_color(rgb(colors.muted))
                            .child("No matching projects"),
                    );
                } else {
                    for (ix, proj) in filtered.iter().enumerate() {
                        let proj_id = proj.id;
                        let selected = proj_id == self.state.project_id;
                        let highlighted = ix == active;
                        list = list.child(
                            row()
                                .id(("quick-proj", proj.id as usize))
                                .px_3()
                                .py(px(6.))
                                .gap_2()
                                .rounded(px(8.))
                                .cursor_pointer()
                                .justify_between()
                                .when(highlighted, |s| s.bg(rgb(colors.hover)))
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.select_project(proj_id, window, cx);
                                }))
                                .child(
                                    row()
                                        .gap_2()
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            div()
                                                .text_size(px(crate::theme::scaled_ui(13.)))
                                                .child(proj.emoji.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(crate::theme::scaled_ui(13.)))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(colors.text))
                                                .truncate()
                                                .child(proj.name.clone()),
                                        )
                                        .when_some(proj.path_label.as_ref(), |r, path| {
                                            r.child(
                                                div()
                                                    .text_size(px(crate::theme::scaled_ui(11.)))
                                                    .text_color(rgb(colors.muted))
                                                    .truncate()
                                                    .child(path.clone()),
                                            )
                                        }),
                                )
                                .when(selected, |r| {
                                    r.child(
                                        icon(IconName::Check)
                                            .size(px(13.))
                                            .text_color(rgb(colors.blue)),
                                    )
                                }),
                        );
                    }
                }
                container.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(list)
                        .vertical_scrollbar(&self.picker_scroll),
                )
            }
            QuickPicker::Agent => {
                let active = self.state.highlight.min(self.agents.len().saturating_sub(1));
                let mut list = col()
                    .id("quick-agent-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.picker_scroll)
                    .p(px(6.))
                    .gap(px(2.));
                for (ix, agent) in self.agents.iter().enumerate() {
                    let agent_idx = agent.index;
                    let selected = agent_idx == self.state.agent_index;
                    let highlighted = ix == active;
                    list = list.child(
                        row()
                            .id(("quick-agent", agent_idx))
                            .px_3()
                            .py(px(6.))
                            .gap_2()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .justify_between()
                            .when(highlighted, |s| s.bg(rgb(colors.hover)))
                            .hover(|s| s.bg(rgb(colors.hover)))
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_agent(agent_idx, window, cx);
                            }))
                            .child(
                                row()
                                    .gap_2()
                                    .min_w_0()
                                    .flex_1()
                                    .child(icon(Glyph::Brain).size(px(13.)).text_color(rgb(colors.muted)))
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(13.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text))
                                            .child(agent.name.clone()),
                                    )
                                    .when_some(agent.model_hint.as_ref(), |r, hint| {
                                        r.child(
                                            div()
                                                .text_size(px(crate::theme::scaled_ui(11.)))
                                                .text_color(rgb(colors.muted))
                                                .truncate()
                                                .child(hint.clone()),
                                        )
                                    }),
                            )
                            .when(selected, |r| {
                                r.child(
                                    icon(IconName::Check)
                                        .size(px(13.))
                                        .text_color(rgb(colors.blue)),
                                )
                            }),
                    );
                }
                container.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(list)
                        .vertical_scrollbar(&self.picker_scroll),
                )
            }
        }
    }
}

impl Render for QuickComposer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let can_submit = self.state.can_submit(&self.projects);
        let project = self.current_project();
        let agent = self.current_agent();
        let project_label = project
            .map(|p| format!("{} {}", p.emoji, p.name))
            .unwrap_or_else(|| "No project".to_string());
        let agent_label = match agent {
            Some(a) => match &a.model_hint {
                Some(model) => format!("{} · {}", a.name, model),
                None => a.name.clone(),
            },
            None => "Agent".to_string(),
        };

        let card = col()
            .size_full()
            .relative()
            .overflow_hidden()
            .rounded(px(colors.corner(RADIUS)))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .shadow_lg()
            .text_color(rgb(colors.text))
            .bg(colors.popover_bg())
            .child(
                div()
                    .px_4()
                    .pt_3()
                    .pb_2()
                    .key_context("QuickComposer")
                    .child(
                        Input::new(&self.input)
                            .appearance(false)
                            .p_0()
                            .text_size(px(crate::theme::scaled_ui(15.))),
                    ),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(colors.border))
                    .justify_between()
                    .gap_2()
                    .child(
                        row()
                            .gap_1()
                            .min_w_0()
                            .child(
                                row()
                                    .id("quick-project-btn")
                                    .h(px(26.))
                                    .max_w(px(220.))
                                    .px(px(8.))
                                    .gap(px(5.))
                                    .rounded(px(7.))
                                    .cursor_pointer()
                                    .text_size(px(crate::theme::scaled_ui(12.)))
                                    .text_color(rgb(if self.state.picker == Some(QuickPicker::Project) {
                                        colors.text
                                    } else {
                                        colors.muted
                                    }))
                                    .when(self.state.picker == Some(QuickPicker::Project), |s| {
                                        s.bg(rgb(colors.hover))
                                    })
                                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default()
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_picker(QuickPicker::Project, window, cx);
                                    }))
                                    .tooltip(|w, cx| Tooltip::new("Choose project").build(w, cx))
                                    .child(div().truncate().child(project_label))
                                    .child(icon(IconName::ChevronDown).size(px(12.))),
                            )
                            .child(
                                row()
                                    .id("quick-agent-btn")
                                    .h(px(26.))
                                    .max_w(px(220.))
                                    .px(px(8.))
                                    .gap(px(5.))
                                    .rounded(px(7.))
                                    .cursor_pointer()
                                    .text_size(px(crate::theme::scaled_ui(12.)))
                                    .text_color(rgb(if self.state.picker == Some(QuickPicker::Agent) {
                                        colors.text
                                    } else {
                                        colors.muted
                                    }))
                                    .when(self.state.picker == Some(QuickPicker::Agent), |s| {
                                        s.bg(rgb(colors.hover))
                                    })
                                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default()
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_picker(QuickPicker::Agent, window, cx);
                                    }))
                                    .tooltip(|w, cx| Tooltip::new("Choose agent").build(w, cx))
                                    .child(icon(Glyph::Brain).size(px(13.)))
                                    .child(div().truncate().child(agent_label))
                                    .child(icon(IconName::ChevronDown).size(px(12.))),
                            ),
                    )
                    .child(
                        row()
                            .gap_2()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .text_size(px(crate::theme::scaled_ui(11.)))
                                    .text_color(rgb(colors.muted))
                                    .child("esc dismiss · ⌘↵ background"),
                            )
                            .child(
                                row()
                                    .id("quick-send-btn")
                                    .h(px(26.))
                                    .px(px(10.))
                                    .gap(px(5.))
                                    .rounded(px(7.))
                                    .text_size(px(crate::theme::scaled_ui(12.)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .when(can_submit, |s| {
                                        s.cursor_pointer()
                                            .bg(rgb(colors.blue_tint))
                                            .text_color(rgb(colors.blue))
                                            .hover(|s| s.bg(rgb(colors.blue)).text_color(rgb(colors.background)))
                                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                                window.prevent_default()
                                            })
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.submit(true, window, cx);
                                            }))
                                    })
                                    .when(!can_submit, |s| {
                                        s.bg(rgb(colors.hover)).text_color(rgb(colors.muted))
                                    })
                                    .tooltip(|w, cx| {
                                        Tooltip::new("Send & open thread · ↵\nSend in background · ⌘↵")
                                            .build(w, cx)
                                    })
                                    .child(icon(IconName::ArrowUp).size(px(13.)))
                                    .child("Send"),
                            ),
                    ),
            )
            .when(self.state.picker.is_some(), |c| {
                c.child(self.render_picker(colors, cx))
            });

        div()
            .size_full()
            .key_context("QuickComposer")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &QuickComposerSubmit, window, cx| {
                this.submit(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &QuickComposerSubmitBackground, window, cx| {
                this.submit(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &QuickComposerDismiss, window, cx| {
                this.handle_dismiss(window, cx);
            }))
            .on_action(cx.listener(|this, _: &QuickComposerPickerUp, _, cx| {
                this.step_picker(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &QuickComposerPickerDown, _, cx| {
                this.step_picker(1, cx);
            }))
            .on_action(cx.listener(|this, _: &QuickComposerPickerAccept, window, cx| {
                this.accept_picker(window, cx);
            }))
            .child(card)
    }
}

impl Workspace {
    fn quick_projects(&self) -> Vec<QuickProject> {
        self.projects
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.path
                    .as_ref()
                    .is_none_or(|path| !self.hidden_projects.contains(path))
            })
            .map(|(index, p)| QuickProject {
                index,
                id: p.id,
                name: p.name.clone(),
                path_label: p.path.as_deref().map(|path| tilde(path)),
                emoji: p.emoji.clone(),
            })
            .collect()
    }

    fn quick_agents(&self) -> Vec<QuickAgent> {
        let active_model = self
            .setting(Role::Model)
            .and_then(|s| s.choices.iter().find(|c| c.id == s.current))
            .map(|c| c.name.clone());
        let current_thread_agent = self.current_thread().map(|t| t.agent);
        self.settings
            .agents
            .iter()
            .enumerate()
            .map(|(index, spec)| QuickAgent {
                index,
                name: spec.name.clone(),
                model_hint: (current_thread_agent == Some(index))
                    .then(|| active_model.clone())
                    .flatten(),
            })
            .collect()
    }

    pub(super) fn toggle_quick_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.quick_composer.window.take() {
            if let Some(view) = self.quick_composer.view.take() {
                let state = view.read(cx).state.clone();
                self.quick_composer.saved = state;
            }
            self.quick_composer._events = None;
            let _ = handle.update(cx, |_, window, _| window.remove_window());
            return;
        }
        self.open_quick_composer(window, cx);
    }

    pub(super) fn close_quick_composer(&mut self, cx: &mut Context<Self>) {
        self.quick_composer._events = None;
        self.quick_composer.view = None;
        if let Some(handle) = self.quick_composer.window.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    pub(super) fn open_quick_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = self.quick_composer.window
            && handle
                .update(cx, |_, quick_window, _| {
                    quick_window.activate_window();
                })
                .is_ok()
        {
            if let Some(view) = &self.quick_composer.view {
                let view = view.clone();
                let _ = handle.update(cx, |_, quick_window, cx| {
                    view.update(cx, |v, cx| v.focus_input(quick_window, cx));
                });
            }
            return;
        }

        let projects = self.quick_projects();
        let agents = self.quick_agents();
        let current_project_id = self.projects.get(self.project).map(|p| p.id).unwrap_or(0);
        if !self.quick_composer.initialized {
            self.quick_composer.saved =
                QuickComposerState::new(current_project_id, self.settings.agent);
            self.quick_composer.initialized = true;
        }
        self.quick_composer
            .saved
            .reopen(&projects, current_project_id, &agents, self.settings.agent);
        let initial_state = self.quick_composer.saved.clone();

        let display = cx.primary_display();
        let size = gpui::size(px(WIDTH), px(INITIAL_HEIGHT));
        let bounds = match &display {
            Some(display) => {
                let area = display.bounds();
                gpui::Bounds {
                    origin: gpui::point(
                        area.origin.x + (area.size.width - size.width) / 2.,
                        area.origin.y + area.size.height * TOP_FRACTION,
                    ),
                    size,
                }
            }
            None => gpui::Bounds::centered(None, size, cx),
        };
        let window_background = if palette(cx).glass() {
            WindowBackgroundAppearance::Blurred
        } else {
            WindowBackgroundAppearance::Opaque
        };
        let created_view: Rc<RefCell<Option<Entity<QuickComposer>>>> = Rc::new(RefCell::new(None));
        let created_slot = created_view.clone();
        let handle = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                display_id: display.map(|d| d.id()),
                kind: WindowKind::PopUp,
                titlebar: None,
                is_resizable: false,
                is_minimizable: false,
                window_background,
                app_id: Some("chat.quick-composer".into()),
                ..Default::default()
            },
            move |quick_window, cx| {
                quick_window.set_window_title("Quick Composer");
                crate::theme::sync(quick_window, cx);
                quick_window
                    .observe_window_appearance(crate::theme::sync)
                    .detach();
                let view = cx.new(|cx| {
                    QuickComposer::new(projects, agents, initial_state, quick_window, cx)
                });
                view.update(cx, |v, cx| v.focus_input(quick_window, cx));
                *created_slot.borrow_mut() = Some(view.clone());
                cx.new(|cx| Root::new(view, quick_window, cx))
            },
        );

        let Ok(handle) = handle else {
            return;
        };
        let Some(quick_view) = created_view.borrow_mut().take() else {
            return;
        };

        self.quick_composer._events = Some(cx.subscribe_in(
            &quick_view,
            window,
            move |this, _, event: &QuickComposerEvent, main_window, cx| match event {
                QuickComposerEvent::DraftChanged(draft) => {
                    this.quick_composer.saved.draft = draft.clone();
                }
                QuickComposerEvent::SelectionChanged {
                    project_id,
                    agent_index,
                } => {
                    this.quick_composer.saved.project_id = *project_id;
                    this.quick_composer.saved.agent_index = *agent_index;
                }
                QuickComposerEvent::Dismissed {
                    draft,
                    project_id,
                    agent_index,
                } => {
                    this.quick_composer.saved.draft = draft.clone();
                    this.quick_composer.saved.project_id = *project_id;
                    this.quick_composer.saved.agent_index = *agent_index;
                    this.close_quick_composer(cx);
                }
                QuickComposerEvent::Submitted(launch) => {
                    this.quick_composer.saved.clear_after_submit();
                    this.quick_composer.saved.project_id = launch.project_id;
                    this.quick_composer.saved.agent_index = launch.agent_index;
                    this.close_quick_composer(cx);
                    this.launch_quick_composer(launch.clone(), main_window, cx);
                }
            },
        ));
        self.quick_composer.view = Some(quick_view);
        self.quick_composer.window = Some(handle);
    }

    fn launch_quick_composer(
        &mut self,
        launch: QuickLaunch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project_index) = self.projects.iter().position(|p| p.id == launch.project_id)
        else {
            return;
        };
        let project = &self.projects[project_index];
        let project_id = project.id;
        let disabled_skills = project
            .path
            .as_deref()
            .map(|path| self.settings.disabled_skills_for(path))
            .unwrap_or_default();
        let agent = if launch.agent_index < self.settings.agents.len() {
            launch.agent_index
        } else {
            self.settings.agent
        };
        let prompt = launch.prompt.trim().to_string();
        if prompt.is_empty() {
            return;
        }
        let prompt = crate::canvas::expand_command(&prompt).unwrap_or(prompt);
        let was_current = self.project == project_index;
        let index = self.prepare_fresh_thread(
            project_index,
            agent,
            disabled_skills,
            None,
            was_current,
            cx,
        );
        self.expanded_projects.insert(project_id);
        self.closing_projects.remove(&project_id);

        if self.projects[project_index].threads[index]
            .session
            .is_none()
        {
            self.connect(project_index, index, cx);
        }

        let title = prompt.lines().next().unwrap_or_default().to_string();
        let thread = &mut self.projects[project_index].threads[index];
        thread.title = title.into();
        let thread_id = thread.id;

        let root_for_checkpoint = {
            let roots = self.projects[project_index].roots();
            resolve_active_roots(
                roots,
                Some(&self.projects[project_index].threads[index].worktrees),
            )
            .into_iter()
            .next()
        };

        if let Some(root) = root_for_checkpoint {
            self.next_checkpoint_generation = self.next_checkpoint_generation.wrapping_add(1);
            let generation = self.next_checkpoint_generation;
            self.pending_checkpoints.insert(
                thread_id,
                PendingCheckpoint {
                    generation,
                    shown: prompt.clone().into(),
                },
            );
            let thread = &mut self.projects[project_index].threads[index];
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
                    shown: prompt.clone(),
                    text: prompt,
                });
            } else {
                self.spawn_pre_turn_checkpoint(
                    thread_id,
                    generation,
                    root,
                    prompt.clone(),
                    prompt,
                    cx,
                );
            }
        } else {
            let thread = &mut self.projects[project_index].threads[index];
            let final_text = Self::attach_pending_thread_context(thread, prompt.clone());
            thread.submit(prompt, final_text, false);
        }

        if launch.foreground {
            if self.project != project_index {
                self.select_project(project_index, cx);
            }
            self.select_thread(index, cx);
            self.active = 0;
            self.follow = true;
            self.transcript.scroll_to_bottom();
            window.activate_window();
            cx.activate(true);
        }
        self.save_soon(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{QuickAgent, QuickComposerState, QuickLaunch, QuickPicker, QuickProject};

    fn sample_projects() -> Vec<QuickProject> {
        vec![
            QuickProject {
                index: 0,
                id: 1,
                name: "Chats".into(),
                path_label: None,
                emoji: "💬".into(),
            },
            QuickProject {
                index: 1,
                id: 2,
                name: "chat".into(),
                path_label: Some("~/Documents/personal/forks/chat".into()),
                emoji: "🦀".into(),
            },
            QuickProject {
                index: 2,
                id: 3,
                name: "monocode".into(),
                path_label: Some("~/code/monocode".into()),
                emoji: "⚡".into(),
            },
        ]
    }

    fn sample_agents() -> Vec<QuickAgent> {
        vec![
            QuickAgent {
                index: 0,
                name: "Claude".into(),
                model_hint: Some("Sonnet".into()),
            },
            QuickAgent {
                index: 1,
                name: "Codex".into(),
                model_hint: None,
            },
        ]
    }

    #[test]
    fn reopen_preserves_draft_and_valid_selection() {
        let projects = sample_projects();
        let agents = sample_agents();
        let mut state = QuickComposerState::new(2, 0);
        state.draft = "Investigate frosted glass rendering".into();
        state.picker = Some(QuickPicker::Project);
        state.query = "mono".into();

        state.reopen(&projects, 1, &agents, 0);
        assert_eq!(state.draft, "Investigate frosted glass rendering");
        assert_eq!(state.project_id, 2);
        assert_eq!(state.agent_index, 0);
        assert_eq!(state.picker, None);
        assert!(state.query.is_empty());
    }

    #[test]
    fn reopen_falls_back_when_project_or_agent_removed() {
        let projects = vec![sample_projects().remove(0)];
        let agents = vec![sample_agents().remove(1)];
        let mut state = QuickComposerState::new(3, 0);
        state.draft = "Keep this draft".into();

        state.reopen(&projects, 1, &agents, 1);
        assert_eq!(state.draft, "Keep this draft");
        assert_eq!(state.project_id, 1);
        assert_eq!(state.agent_index, 1);
    }

    #[test]
    fn filter_projects_matches_name_or_path_case_insensitively() {
        let projects = sample_projects();
        let mut state = QuickComposerState::new(1, 0);

        assert_eq!(state.filter_projects(&projects).len(), 3);

        state.query = "FORKS/CHAT".into();
        let matched = state.filter_projects(&projects);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].name, "chat");

        state.query = "mono".into();
        let matched = state.filter_projects(&projects);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, 3);
    }

    #[test]
    fn step_highlight_wraps_in_both_directions() {
        let mut state = QuickComposerState::new(1, 0);
        state.step_highlight(-1, 3);
        assert_eq!(state.highlight, 2);
        state.step_highlight(1, 3);
        assert_eq!(state.highlight, 0);
        state.step_highlight(1, 0);
        assert_eq!(state.highlight, 0);
    }

    #[test]
    fn build_launch_rejects_blank_draft_and_clears_after_submit() {
        let projects = sample_projects();
        let mut state = QuickComposerState::new(3, 1);
        state.draft = "   \n  ".into();
        assert!(!state.can_submit(&projects));
        assert_eq!(state.build_launch(&projects, true), None);

        state.draft = "  Add Spotlight quick composer  ".into();
        let launch = state.build_launch(&projects, false).unwrap();
        assert_eq!(
            launch,
            QuickLaunch {
                project_id: 3,
                agent_index: 1,
                prompt: "Add Spotlight quick composer".into(),
                foreground: false,
            }
        );

        state.clear_after_submit();
        assert!(state.draft.is_empty());
        assert_eq!(state.project_id, 3);
        assert_eq!(state.agent_index, 1);
    }
}
