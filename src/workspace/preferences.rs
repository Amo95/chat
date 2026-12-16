//! Settings: sections listed down the left under a search box, and the
//! section picked as a titled page of rows, each a name, a description and a
//! control. Searching lists the matching rows from every section.
use super::ui::*;
use super::*;
use crate::{
    icons::Glyph,
    menu::{Entry as MenuEntry, Item},
    motion::{self, Surface},
    settings::{
        AgentSpec, AppearanceMode, LightThemePreset, NotificationKind, NotificationSound,
        ThemePreset,
    },
    theme::SYSTEM_UI,
};
use gpui_component::{
    Disableable, IconName, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    kbd::Kbd,
    notification::Notification,
    radio::Radio,
    switch::Switch,
    tooltip::Tooltip,
};

/// Monospace families worth offering first, where installed.
const SUGGESTED_MONO: &[&str] = &[
    "Geist Mono",
    "Google Sans Mono",
    "SF Mono",
    "Menlo",
    "Monaco",
    "JetBrains Mono",
    "Fira Code",
    "Berkeley Mono",
    "IBM Plex Mono",
    "Cascadia Code",
    "Source Code Pro",
    "Commit Mono",
    "Iosevka",
    "Hack",
];
/// The page's width, and the control column inside it. Descriptions get what
/// is left as a fixed width: wrapped text in a flex column is measured before
/// the column has its width, and runs into the control.
const PAGE: f32 = 640.;
const CONTROL: f32 = 220.;
const GAP: f32 = 24.;

/// Interface families worth offering first, where installed.
const SUGGESTED_UI: &[&str] = &["Geist", "Google Sans", "SF Pro", "Inter", "Helvetica Neue", "IBM Plex Sans", "Avenir Next"];

const SAMPLE: &str = "fn open(&mut self, kind: TabKind) -> usize {\n\t// Focus the tab if it's already open.\n\tself.tabs.iter().position(|t| t.kind == kind).unwrap_or(0)\n}";

/// Tab widths offered; anything 1–8 in the settings file is honoured.
const TAB_WIDTHS: &[usize] = &[2, 4, 8];

/// The choices for how thinking and tool calls show, as the select lists them.
const ACTIVITY_MODES: &[(ActivityMode, &str)] =
    &[(ActivityMode::Summary, "Summary"), (ActivityMode::Visible, "Visible"), (ActivityMode::Hidden, "Hidden")];

/// The sidebar beside the page.
const SIDEBAR: f32 = 210.;

/// The pages of settings, in the sidebar's order.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    #[default]
    Appearance,
    Editor,
    Chat,
    Agents,
}
impl Section {
    const ALL: [Section; 4] = [Section::Appearance, Section::Editor, Section::Chat, Section::Agents];
    fn title(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Editor => "Editor",
            Section::Chat => "Chat",
            Section::Agents => "Agents",
        }
    }
    fn icon(self) -> IconName {
        match self {
            Section::Appearance => IconName::Palette,
            Section::Editor => IconName::File,
            Section::Chat => IconName::Asterisk,
            Section::Agents => IconName::Bot,
        }
    }
}

/// One setting: where it lives, what it's called and does, and its control.
struct Row {
    section: Section,
    group: &'static str,
    title: &'static str,
    description: SharedString,
    control: AnyElement,
}
impl Row {
    fn matches(&self, query: &str) -> bool {
        [self.title, self.description.as_ref(), self.group, self.section.title()]
            .iter()
            .any(|t| t.to_lowercase().contains(query))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FontRole {
    Ui,
    Mono,
}

fn setting(colors: Palette, title: &str, description: &str, control: impl IntoElement) -> Div {
    let name = title.to_string();
    row()
        .debug_selector(move || format!("pref-row:{name}"))
        .w(px(PAGE))
        .gap(px(GAP))
        .py(px(14.))
        .border_b_1()
        .border_color(rgb(colors.row_border))
        .child(
            col()
                .w(px(PAGE - CONTROL - GAP))
                .flex_shrink_0()
                .gap(px(3.))
                .child(div().text_size(px(crate::theme::scaled_ui(14.))).child(title.to_string()))
                .child(
                    div()
                        .text_size(px(crate::theme::scaled_ui(13.)))
                        .line_height(relative(1.45))
                        .text_color(rgb(colors.muted))
                        .child(description.to_string()),
                ),
        )
        // Controls sit against the right edge, whatever their width.
        .child(row().flex_1().min_w_0().justify_end().child(control))
}

fn group(colors: Palette, title: &str) -> Div {
    div()
        .pt_6()
        .pb_1()
        .font_family(mono())
        .text_size(px(crate::theme::mono_size()))
        .text_color(rgb(colors.muted))
        .border_b_1()
        .border_color(rgb(colors.row_border))
        .child(title.to_string())
}

/// A section title used above self-contained cards, without the divider that
/// ordinary setting groups use between individual rows.
fn card_section_header(colors: Palette, title: &str) -> Div {
    div()
        .pt_5()
        .pb_2()
        .text_size(px(crate::theme::scaled_ui(12.)))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(colors.muted))
        .child(title.to_string())
}

/// A font picker's face: the family's name, set in that family.
fn picker(colors: Palette, id: &'static str, family: SharedString, label: SharedString) -> Stateful<Div> {
    picker_sized(colors, id, CONTROL, family, label)
}

fn picker_sized(
    colors: Palette,
    id: &'static str,
    width: f32,
    family: SharedString,
    label: SharedString,
) -> Stateful<Div> {
    row()
        .id(id)
        .h(px(28.))
        .w(px(width))
        .pl(px(10.))
        .pr(px(8.))
        .gap_2()
        .rounded(px(colors.corner(6.)))
        .border_1()
        .border_color(rgb(colors.border))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(colors.hover)))
        .child(one_line(label, 18.).flex_1().min_w_0().font_family(family))
        .child(icon(IconName::ChevronsUpDown).size(px(13.)).text_color(rgb(colors.muted)))
}

impl Workspace {
    pub(super) fn open_prefs(&mut self, _: &OpenPreferences, window: &mut Window, cx: &mut Context<Self>) {
        self.open_prefs_with_motion(false, window, cx);
    }

    pub(super) fn open_prefs_from_click(
        &mut self,
        pointer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_prefs_with_motion(pointer, window, cx);
    }

    fn open_prefs_with_motion(
        &mut self,
        pointer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs_open = true;
        self.prefs_exiting = false;
        self.prefs_exit_generation = self.prefs_exit_generation.wrapping_add(1);
        self.prefs_motion = pointer && !motion::reduced();
        self.popup = None;
        self.refresh_agent_auth();
        self.refresh_ztk_status();
        self.refresh_revisit_status();
        self.prefs_search.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }
    /// Show `section`'s page, leaving any search.
    fn show_prefs_section(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs_section = section;
        self.prefs_search.update(cx, |s, cx| s.set_value("", window, cx));
        self.prefs_page_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }
    /// Open the settings file itself in a tab, for what has no control here.
    fn edit_settings_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = crate::settings::dir().map(|d| d.join("settings.json")) else { return };
        if !path.exists() {
            let _ = self.settings.save();
        }
        self.close_prefs_immediately(window, cx);
        self.open(TabKind::File(path), cx);
    }
    fn close_prefs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs_open = false;
        self.popup = None;
        self.composer.update(cx, |c, cx| c.focus(window, cx));
        if self.prefs_motion && !motion::reduced() {
            self.prefs_exiting = true;
            self.prefs_exit_generation = self.prefs_exit_generation.wrapping_add(1);
            let generation = self.prefs_exit_generation;
            let weak = cx.weak_entity();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Surface::Dialog.duration(false) + std::time::Duration::from_millis(16))
                    .await;
                let _ = weak.update(cx, |s, cx| {
                    if !s.prefs_open && s.prefs_exit_generation == generation {
                        s.prefs_exiting = false;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn close_prefs_immediately(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs_open = false;
        self.prefs_exiting = false;
        self.prefs_exit_generation = self.prefs_exit_generation.wrapping_add(1);
        self.popup = None;
        self.composer.update(cx, |c, cx| c.focus(window, cx));
        cx.notify();
    }
    fn close_prefs_from_click(
        &mut self,
        pointer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if pointer {
            self.close_prefs(window, cx);
        } else {
            self.close_prefs_immediately(window, cx);
        }
    }
    /// Pick a font for `role`; `None` goes back to the default. Saved at once.
    fn set_font(&mut self, role: FontRole, family: Option<String>, cx: &mut Context<Self>) {
        match role {
            FontRole::Ui => self.settings.ui_font = family,
            FontRole::Mono => self.settings.mono_font = family,
        }
        let _ = self.settings.save();
        self.apply_typography(cx);
        cx.notify();
    }

    fn apply_typography(&self, cx: &mut Context<Self>) {
        crate::theme::set_fonts(
            self.settings.ui_font.as_deref(),
            self.settings.mono_font.as_deref(),
            self.settings.ui_font_size,
            self.settings.mono_font_size,
            cx,
        );
    }

    pub(super) fn set_monospace_ui(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings.monospace_ui = enabled;
        let _ = self.settings.save();
        crate::theme::set_monospace_ui(enabled, cx);
        cx.notify();
    }

    fn monospace_ui_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        row().child(
            div()
                .debug_selector(|| "pref-monospace-ui".into())
                .child(
                    Switch::new("pref-monospace-ui")
                        .checked(self.settings.monospace_ui)
                        .on_click(move |on, _, cx| {
                            let on = *on;
                            let _ = this.update(cx, |s, cx| s.set_monospace_ui(on, cx));
                        }),
                ),
        )
    }

    pub(super) fn apply_theme(&self, window: &Window, cx: &mut Context<Self>) {
        crate::theme::set_theme(
            self.settings.appearance_mode,
            self.settings.theme_preset,
            self.settings.light_theme_preset,
            window,
            cx,
        );
    }

    pub(super) fn set_appearance_mode(
        &mut self,
        mode: AppearanceMode,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.appearance_mode = mode;
        let _ = self.settings.save();
        self.apply_theme(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_light_dark(&mut self, window: &Window, cx: &mut Context<Self>) {
        let next = if palette(cx).dark {
            AppearanceMode::Light
        } else {
            AppearanceMode::Dark
        };
        self.set_appearance_mode(next, window, cx);
    }

    pub(super) fn set_theme_preset(
        &mut self,
        preset: ThemePreset,
        switch_to_dark: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.theme_preset = preset;
        if switch_to_dark && !palette(cx).dark {
            self.settings.appearance_mode = AppearanceMode::Dark;
        }
        let _ = self.settings.save();
        self.apply_theme(window, cx);
        cx.notify();
    }

    pub(super) fn set_light_theme_preset(
        &mut self,
        preset: LightThemePreset,
        switch_to_light: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.light_theme_preset = preset;
        if switch_to_light && palette(cx).dark {
            self.settings.appearance_mode = AppearanceMode::Light;
        }
        let _ = self.settings.save();
        self.apply_theme(window, cx);
        cx.notify();
    }

    /// Expanding pill segmented control for System / Light / Dark mode.
    /// Inactive modes stay as compact icons while the active mode expands to reveal its label.
    fn appearance_mode_pill(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let current = self.settings.appearance_mode;
        let mut track = row()
            .id("pref-appearance-mode")
            .p(px(3.))
            .gap(px(2.))
            .rounded_full()
            .bg(rgb(colors.chrome))
            .border_1()
            .border_color(rgb(colors.border));

        for mode in AppearanceMode::ALL {
            let active = current == mode;
            let glyph: gpui_component::Icon = match mode {
                AppearanceMode::System => Glyph::Monitor.into(),
                AppearanceMode::Light => IconName::Sun.into(),
                AppearanceMode::Dark => IconName::Moon.into(),
            };
            let tip = match mode {
                AppearanceMode::System => "Follow macOS appearance",
                AppearanceMode::Light => "Use Light mode",
                AppearanceMode::Dark => "Use Dark mode",
            };
            let id = match mode {
                AppearanceMode::System => "pref-mode-system",
                AppearanceMode::Light => "pref-mode-light",
                AppearanceMode::Dark => "pref-mode-dark",
            };
            let mut seg = row()
                .id(id)
                .h(px(26.))
                .rounded_full()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(move |s, _, w, cx| s.set_appearance_mode(mode, w, cx)));

            if active {
                seg = seg
                    .px(px(10.))
                    .gap(px(6.))
                    .bg(rgb(colors.background))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .child(icon(glyph).size(px(13.)).text_color(rgb(colors.blue)))
                    .child(
                        div()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text))
                            .child(mode.label()),
                    );
            } else {
                seg = seg
                    .w(px(30.))
                    .text_color(rgb(colors.muted))
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
                    .child(icon(glyph).size(px(13.)));
            }
            track = track.child(seg);
        }
        div().child(track)
    }

    fn theme_preset_picker(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let preset = self.settings.theme_preset;
        self.popover_trigger(
            "pref-theme-preset",
            picker(
                colors,
                "pref-theme-preset-button",
                crate::theme::ui_font(),
                preset.label().into(),
            ),
            Corner::TopRight,
            CONTROL,
            None,
            |s, weak, _| {
                ThemePreset::ALL
                    .iter()
                    .map(|&preset| {
                        let weak = weak.clone();
                        MenuEntry::Item(
                            Item::new(preset.label())
                                .checked(s.settings.theme_preset == preset)
                                .on_click(move |window, cx| {
                                    let _ = weak.update(cx, |s, cx| {
                                        s.set_theme_preset(preset, true, window, cx)
                                    });
                                }),
                        )
                    })
                    .collect()
            },
            cx,
        )
    }

    fn light_theme_preset_picker(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let preset = self.settings.light_theme_preset;
        self.popover_trigger(
            "pref-light-theme-preset",
            picker(
                colors,
                "pref-light-theme-preset-button",
                crate::theme::ui_font(),
                preset.label().into(),
            ),
            Corner::TopRight,
            CONTROL,
            None,
            |s, weak, _| {
                LightThemePreset::ALL
                    .iter()
                    .map(|&preset| {
                        let weak = weak.clone();
                        MenuEntry::Item(
                            Item::new(preset.label())
                                .checked(s.settings.light_theme_preset == preset)
                                .on_click(move |window, cx| {
                                    let _ = weak.update(cx, |s, cx| {
                                        s.set_light_theme_preset(preset, true, window, cx)
                                    });
                                }),
                        )
                    })
                    .collect()
            },
            cx,
        )
    }

    /// Miniature workspace swatch card for a single light or dark theme.
    fn theme_swatch_card(
        colors: Palette,
        id: (&'static str, usize),
        preview: Palette,
        name: &'static str,
        subtitle: &'static str,
        selected: bool,
        active_now: bool,
    ) -> Stateful<Div> {
        let card_bg = if selected {
            colors.selected
        } else {
            colors.panel
        };
        let card_border = if active_now {
            colors.blue
        } else if selected {
            colors.border
        } else {
            colors.row_border
        };
        let mini_workspace = row()
            .w_full()
            .h(px(54.))
            .rounded(px(preview.corner(6.)))
            .overflow_hidden()
            .bg(preview.surface_bg())
            .border_1()
            .border_color(rgb(preview.border))
            .child(
                col()
                    .w(px(14.))
                    .h_full()
                    .bg(rgb(preview.chrome))
                    .border_r_1()
                    .border_color(rgb(preview.row_border))
                    .items_center()
                    .pt(px(6.))
                    .gap(px(4.))
                    .child(div().size(px(5.)).rounded_full().bg(rgb(preview.lanes[0])))
                    .child(div().size(px(5.)).rounded_full().bg(rgb(preview.lanes[1])))
                    .child(div().size(px(5.)).rounded_full().bg(rgb(preview.lanes[2]))),
            )
            .child(
                col()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .child(
                        row()
                            .h(px(13.))
                            .w_full()
                            .px(px(5.))
                            .gap(px(4.))
                            .items_center()
                            .bg(rgb(preview.chrome))
                            .border_b_1()
                            .border_color(rgb(preview.row_border))
                            .child(
                                div()
                                    .w(px(28.))
                                    .h(px(7.))
                                    .rounded(px(2.))
                                    .bg(rgb(preview.background)),
                            )
                            .child(
                                div()
                                    .w(px(18.))
                                    .h(px(5.))
                                    .rounded(px(2.))
                                    .bg(Hsla::from(rgb(preview.muted)).opacity(0.35)),
                            ),
                    )
                    .child(
                        col()
                            .flex_1()
                            .p(px(6.))
                            .gap(px(4.))
                            .justify_center()
                            .child(
                                row()
                                    .gap(px(4.))
                                    .items_center()
                                    .child(
                                        div()
                                            .w(px(26.))
                                            .h(px(4.))
                                            .rounded_full()
                                            .bg(rgb(preview.blue)),
                                    )
                                    .child(
                                        div()
                                            .w(px(44.))
                                            .h(px(4.))
                                            .rounded_full()
                                            .bg(Hsla::from(rgb(preview.text)).opacity(0.75)),
                                    ),
                            )
                            .child(
                                row()
                                    .gap(px(4.))
                                    .items_center()
                                    .child(
                                        div()
                                            .w(px(54.))
                                            .h(px(4.))
                                            .rounded_full()
                                            .bg(Hsla::from(rgb(preview.muted)).opacity(0.6)),
                                    )
                                    .child(
                                        div()
                                            .w(px(16.))
                                            .h(px(4.))
                                            .rounded_full()
                                            .bg(rgb(preview.green)),
                                    ),
                            )
                            .child(
                                row()
                                    .gap(px(4.))
                                    .items_center()
                                    .child(
                                        div()
                                            .w(px(18.))
                                            .h(px(4.))
                                            .rounded_full()
                                            .bg(rgb(preview.amber)),
                                    )
                                    .child(
                                        div()
                                            .w(px(30.))
                                            .h(px(4.))
                                            .rounded_full()
                                            .bg(Hsla::from(rgb(preview.quiet)).opacity(0.65)),
                                    ),
                            ),
                    ),
            );

        col()
            .id(id)
            .w(px(206.))
            .p(px(8.))
            .gap(px(7.))
            .rounded(px(colors.corner(9.)))
            .bg(rgb(card_bg))
            .border_1()
            .border_color(rgb(card_border))
            .cursor_pointer()
            .hover(move |s| s.border_color(rgb(colors.blue)))
            .child(mini_workspace)
            .child(
                row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(crate::theme::scaled_ui(12.5)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.text))
                                    .child(name),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(crate::theme::scaled_ui(11.)))
                                    .text_color(rgb(colors.muted))
                                    .child(subtitle),
                            ),
                    )
                    .when(selected, |s| {
                        s.child(
                            div()
                                .size(px(18.))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(rgb(if active_now {
                                    colors.blue
                                } else {
                                    colors.border
                                }))
                                .child(
                                    icon(IconName::Check)
                                        .size(px(11.))
                                        .text_color(rgb(if active_now {
                                            colors.primary_text
                                        } else {
                                            colors.text
                                        })),
                                ),
                        )
                    }),
            )
    }

    fn theme_gallery(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        let mut light_grid = div().w(px(PAGE)).flex().flex_wrap().gap(px(10.));
        for (i, &preset) in LightThemePreset::ALL.iter().enumerate() {
            let selected = self.settings.light_theme_preset == preset;
            let active_now = selected && !colors.dark;
            light_grid = light_grid.child(
                Self::theme_swatch_card(
                    colors,
                    ("pref-light-swatch", i),
                    Palette::light(preset),
                    preset.label(),
                    preset.subtitle(),
                    selected,
                    active_now,
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.set_light_theme_preset(preset, true, w, cx);
                })),
            );
        }

        let mut dark_grid = div().w(px(PAGE)).flex().flex_wrap().gap(px(10.));
        for (i, &preset) in ThemePreset::ALL.iter().enumerate() {
            let selected = self.settings.theme_preset == preset;
            let active_now = selected && colors.dark;
            dark_grid = dark_grid.child(
                Self::theme_swatch_card(
                    colors,
                    ("pref-dark-swatch", i),
                    Palette::dark(preset),
                    preset.label(),
                    preset.subtitle(),
                    selected,
                    active_now,
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.set_theme_preset(preset, true, w, cx);
                })),
            );
        }

        col()
            .w(px(PAGE))
            .pt_2()
            .pb_2()
            .child(card_section_header(colors, "Light themes"))
            .child(light_grid)
            .child(card_section_header(colors, "Dark themes"))
            .child(dark_grid)
    }

    fn font_size(&self, role: FontRole) -> f32 {
        match role {
            FontRole::Ui => self.settings.ui_font_size.unwrap_or(crate::theme::UI_SIZE),
            FontRole::Mono => self.settings.mono_font_size.unwrap_or(crate::theme::MONO_SIZE),
        }
    }

    fn set_font_size(&mut self, role: FontRole, size: Option<f32>, cx: &mut Context<Self>) {
        match role {
            FontRole::Ui => self.settings.ui_font_size = size,
            FontRole::Mono => self.settings.mono_font_size = size,
        }
        let _ = self.settings.save();
        self.apply_typography(cx);
        cx.notify();
    }

    fn font_size_picker(&self, role: FontRole, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let size = self.font_size(role);
        let (minus, plus, min, max) = match role {
            FontRole::Ui => ("pref-ui-size-minus", "pref-ui-size-plus", 11., 16.),
            FontRole::Mono => ("pref-mono-size-minus", "pref-mono-size-plus", 10., 16.),
        };
        row()
            .w(px(CONTROL))
            .justify_end()
            .gap_1()
            .child(
                Button::new(minus)
                    .icon(IconName::Minus)
                    .ghost()
                    .xsmall()
                    .disabled(size <= min)
                    .on_click(cx.listener(move |s, _, _, cx| s.set_font_size(role, Some((size - 1.).max(min)), cx))),
            )
            .child(
                div()
                    .w(px(62.))
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(colors.corner(5.)))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .font_family(mono())
                    .text_size(px(crate::theme::scaled_mono(12.)))
                    .child(format!("{size:.0} px")),
            )
            .child(
                Button::new(plus)
                    .icon(IconName::Plus)
                    .ghost()
                    .xsmall()
                    .disabled(size >= max)
                    .on_click(cx.listener(move |s, _, _, cx| s.set_font_size(role, Some((size + 1.).min(max)), cx))),
            )
    }

    fn reset_typography(&mut self, cx: &mut Context<Self>) {
        self.settings.ui_font = None;
        self.settings.mono_font = None;
        self.settings.ui_font_size = None;
        self.settings.mono_font_size = None;
        let _ = self.settings.save();
        self.apply_typography(cx);
        cx.notify();
    }

    fn set_default_agent(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.settings.agents.len() {
            self.settings.agent = index;
            let _ = self.settings.save();
            cx.notify();
        }
    }

    fn remove_agent(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.settings.agents.len() <= 1 || index >= self.settings.agents.len() {
            return;
        }
        self.settings.agents.remove(index);
        if self.settings.agent >= self.settings.agents.len() {
            self.settings.agent = self.settings.agents.len() - 1;
        } else if self.settings.agent > index {
            self.settings.agent -= 1;
        }
        let _ = self.settings.save();
        self.refresh_agent_auth();
        cx.notify();
    }

    fn add_agent(&mut self, spec: AgentSpec, cx: &mut Context<Self>) {
        if self.settings.agents.iter().any(|a| a.name == spec.name && a.command == spec.command && a.args == spec.args) {
            return;
        }
        self.settings.agents.push(spec);
        let _ = self.settings.save();
        self.refresh_agent_auth();
        cx.notify();
    }

    /// Built-ins are identified by executable and arguments, while custom
    /// entries intentionally retain their existing name-sensitive policy.
    fn add_preset_agent(&mut self, spec: AgentSpec, cx: &mut Context<Self>) {
        if self
            .settings
            .agents
            .iter()
            .any(|agent| agent.same_agent_command(&spec))
        {
            return;
        }
        self.add_agent(spec, cx);
    }

    pub(super) fn add_custom_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.pref_agent_name.read(cx).value().trim().to_string();
        let command = self.pref_agent_command.read(cx).value().trim().to_string();
        if name.is_empty() || command.is_empty() {
            return;
        }
        let args = self.pref_agent_args.read(cx).value().split_whitespace().map(str::to_string).collect();
        self.add_agent(AgentSpec { name, command, args }, cx);
        self.pref_agent_name.update(cx, |s, cx| s.set_value("", window, cx));
        self.pref_agent_command.update(cx, |s, cx| s.set_value("", window, cx));
        self.pref_agent_args.update(cx, |s, cx| s.set_value("", window, cx));
    }

    fn agent_card_row(
        &self,
        colors: Palette,
        i: usize,
        spec: &AgentSpec,
        is_last: bool,
        can_remove: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_default = self.settings.agent == i;
        let cmd_line = if spec.args.is_empty() {
            spec.command.clone()
        } else {
            format!("{} {}", spec.command, spec.args.join(" "))
        };
        let sign_in = spec.sign_in();
        let tip = match &sign_in {
            Some(login) => format!("{cmd_line} · Login: {login}"),
            None => cmd_line.clone(),
        };

        row()
            .w_full()
            .px_4()
            .py(px(12.))
            .gap_3()
            .when(!is_last, |s| {
                s.border_b_1().border_color(rgb(colors.row_border))
            })
            .child(
                row()
                    .size(px(34.))
                    .flex_shrink_0()
                    .justify_center()
                    .rounded(px(8.))
                    .bg(rgb(colors.background))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .child(
                        icon(super::chrome::agent_glyph(Some(spec)))
                            .size(px(16.))
                            .text_color(rgb(if is_default {
                                colors.blue
                            } else {
                                colors.muted
                            })),
                    ),
            )
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        row()
                            .min_w_0()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(crate::theme::scaled_ui(13.5)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(colors.text))
                                    .child(spec.name.clone()),
                            )
                            .when(is_default, |s| {
                                s.child(
                                    row()
                                        .h(px(19.))
                                        .flex_shrink_0()
                                        .px(px(7.))
                                        .rounded_full()
                                        .bg(rgb(colors.blue_tint))
                                        .text_size(px(crate::theme::scaled_ui(11.)))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(colors.blue))
                                        .child("Default"),
                                )
                            })
                            .when_some(
                                match self.agent_auth(i) {
                                    crate::agent::AuthStatus::SignedIn => Some(("Signed in", colors.green, colors.green_tint)),
                                    crate::agent::AuthStatus::SignedOut => Some(("Not signed in", colors.quiet, colors.hover)),
                                    crate::agent::AuthStatus::Unknown => None,
                                },
                                |s, (status_label, fg, bg)| {
                                    s.child(
                                        row()
                                            .h(px(19.))
                                            .flex_shrink_0()
                                            .px(px(7.))
                                            .rounded_full()
                                            .bg(rgb(bg))
                                            .text_size(px(crate::theme::scaled_ui(11.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(fg))
                                            .child(status_label),
                                    )
                                },
                            ),
                    )
                    .child(
                        div()
                            .id(("agent-command", i))
                            .min_w_0()
                            .font_family(mono())
                            .text_size(px(crate::theme::scaled_mono(11.5)))
                            .text_color(rgb(colors.muted))
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                            })
                            .child(one_line(cmd_line, 18.)),
                    ),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .gap(px(6.))
                    .when(!is_default, |s| {
                        s.child(
                            row()
                                .id(("default-agent", i))
                                .h(px(26.))
                                .px(px(10.))
                                .rounded(px(7.))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .cursor_pointer()
                                .tab_index(0)
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                })
                                .text_size(px(crate::theme::scaled_ui(12.)))
                                .text_color(rgb(colors.muted))
                                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                .focus(|s| {
                                    s.bg(rgb(colors.hover))
                                        .border_color(rgb(colors.text))
                                        .text_color(rgb(colors.text))
                                })
                                .child("Set default")
                                .on_click(
                                    cx.listener(move |s, _, _, cx| s.set_default_agent(i, cx)),
                                ),
                        )
                    })
                    .when_some(sign_in, |s, login_cmd| {
                        if self.agent_auth(i) == crate::agent::AuthStatus::SignedIn {
                            // Signed-in rows stay calm: a quiet icon lets the user re-auth or switch accounts.
                            return s.child(
                                row()
                                    .id(("sign-in-agent", i))
                                    .size(px(26.))
                                    .justify_center()
                                    .rounded(px(7.))
                                    .border_1()
                                    .border_color(rgb(colors.border))
                                    .cursor_pointer()
                                    .tab_index(0)
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default()
                                    })
                                    .text_color(rgb(colors.quiet))
                                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                    .focus(|s| {
                                        s.bg(rgb(colors.hover))
                                            .border_color(rgb(colors.text))
                                            .text_color(rgb(colors.text))
                                    })
                                    .tooltip(|window, cx| {
                                        gpui_component::tooltip::Tooltip::new("Sign in again / switch account")
                                            .build(window, cx)
                                    })
                                    .child(icon(crate::icons::Glyph::RotateCcw).size(px(13.)))
                                    .on_click(cx.listener(move |s, _, window, cx| {
                                        s.close_prefs(window, cx);
                                        s.open_agent_login(i, cx);
                                    })),
                            );
                        }
                        let copy_id: ElementId = ("copy-agent-login", i).into();
                        let copied = super::md::recently_copied(&copy_id);
                        let copy_tip = if copied {
                            "Copied login command".to_string()
                        } else {
                            format!("Copy login command: {login_cmd}")
                        };
                        s.child(
                            row()
                                .id(("sign-in-agent", i))
                                .h(px(26.))
                                .px(px(10.))
                                .rounded(px(7.))
                                .bg(rgb(colors.selected))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .cursor_pointer()
                                .tab_index(0)
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                })
                                .text_size(px(crate::theme::scaled_ui(12.)))
                                .text_color(rgb(colors.text))
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .focus(|s| s.bg(rgb(colors.hover)).border_color(rgb(colors.text)))
                                .child("Sign in")
                                .on_click(cx.listener(move |s, _, window, cx| {
                                    s.close_prefs(window, cx);
                                    s.open_agent_login(i, cx);
                                })),
                        )
                        .child(
                            row()
                                .id(copy_id.clone())
                                .size(px(26.))
                                .justify_center()
                                .rounded(px(7.))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .cursor_pointer()
                                .tab_index(0)
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                })
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .focus(|s| s.bg(rgb(colors.hover)).border_color(rgb(colors.text)))
                                .tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(copy_tip.clone())
                                        .build(window, cx)
                                })
                                .child(
                                    icon(if copied {
                                        IconName::Check
                                    } else {
                                        IconName::Copy
                                    })
                                    .size(px(13.))
                                    .text_color(rgb(
                                        if copied { colors.green } else { colors.muted },
                                    )),
                                )
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        login_cmd.clone(),
                                    ));
                                    super::md::mark_copied(copy_id.clone(), cx);
                                })),
                        )
                    })
                    .child(
                        row()
                            .id(("remove-agent", i))
                            .size(px(26.))
                            .ml(px(2.))
                            .justify_center()
                            .rounded(px(7.))
                            .when(can_remove, |s| {
                                s.cursor_pointer()
                                    .tab_index(0)
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default()
                                    })
                                    .text_color(rgb(colors.quiet))
                                    .hover(|s| {
                                        s.bg(rgb(colors.red_tint)).text_color(rgb(colors.red))
                                    })
                                    .focus(|s| {
                                        s.bg(rgb(colors.red_tint)).text_color(rgb(colors.red))
                                    })
                                    .tooltip(|window, cx| {
                                        gpui_component::tooltip::Tooltip::new("Remove agent")
                                            .build(window, cx)
                                    })
                                    .on_click(cx.listener(move |s, _, _, cx| s.remove_agent(i, cx)))
                            })
                            .when(!can_remove, |s| {
                                s.opacity(0.35).text_color(rgb(colors.quiet))
                            })
                            .child(icon(IconName::Close).size(px(13.))),
                    ),
            )
    }

    pub(super) fn refresh_ztk_status(&mut self) {
        self.ztk_status = crate::ztk::detect(None);
    }

    pub(super) fn ztk_active_for(&self, agent_idx: usize) -> bool {
        ztk_active_in(&self.settings, &self.ztk_status, agent_idx)
    }

    pub(super) fn set_ztk_compression(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.ztk_error = None;
        self.ztk_status = crate::ztk::detect(None);
        if let Some(bin) = self.ztk_status.binary.clone() {
            if let Err(err) = crate::ztk::sync_hooks(&bin, enabled) {
                self.ztk_error = Some(err);
            }
            self.ztk_status = crate::ztk::detect(None);
        }
        self.settings.ztk_compression = enabled;
        let _ = self.settings.save();
        cx.notify();
    }

    /// The `/chat in Claude Code` row; only when a Claude Code agent is configured.
    fn claude_hook_row(&self, colors: Palette, cx: &mut Context<Self>) -> Option<Div> {
        super::handoff::first_claude_agent(&self.settings.agents)?;
        let exe = std::env::current_exe().ok();
        let in_app = exe.as_ref().is_some_and(|e| e.to_string_lossy().contains(".app/Contents/MacOS/"));
        let home = std::env::var("HOME").map(std::path::PathBuf::from).ok();
        let hook = |status: &crate::claude_hook::HookStatus| {
            Button::new("pref-claude-hook").small().label(match status {
                crate::claude_hook::HookStatus::Installed => "Remove",
                crate::claude_hook::HookStatus::OutOfDate => "Update",
                _ => "Add",
            })
        };
        let note = |text: &'static str| div().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.muted)).child(text);
        let action = match (&home, &exe) {
            _ if !in_app => note("Install Chat.app to use /chat.").into_any_element(),
            (Some(home), Some(exe)) => match crate::claude_hook::status(home, exe) {
                crate::claude_hook::HookStatus::Conflict => {
                    note("A chat.md command that Chat didn't write is in ~/.claude/commands.").into_any_element()
                }
                status => {
                    let (home, exe) = (home.clone(), exe.clone());
                    hook(&status)
                        .on_click(cx.listener(move |_, _, window, cx| {
                            let result = if status == crate::claude_hook::HookStatus::Installed {
                                crate::claude_hook::remove(&home)
                            } else {
                                crate::claude_hook::install(&home, &exe)
                            };
                            if let Err(message) = result {
                                window.push_notification(Notification::error(message), cx);
                            }
                            cx.notify();
                        }))
                        .into_any_element()
                }
            },
            _ => div().into_any_element(),
        };
        Some(
            row()
                .w(px(PAGE))
                .mt_3()
                .gap_3()
                .items_center()
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(crate::theme::scaled_ui(14.)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text))
                                .child("/chat in Claude Code"),
                        )
                        .child(
                            div()
                                .text_size(px(crate::theme::scaled_ui(12.5)))
                                .text_color(rgb(colors.muted))
                                .child("Type /chat in Claude Code to move that session here."),
                        ),
                )
                .child(action),
        )
    }

    fn ztk_section(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        let installed = self.ztk_status.installed();
        let enabled = self.settings.ztk_compression && installed;
        let version_badge = match &self.ztk_status.version {
            Some(v) => (format!("v{v}"), colors.green_tint, colors.green),
            None if installed => ("Installed".into(), colors.green_tint, colors.green),
            None => ("Not installed".into(), colors.amber_tint, colors.amber),
        };
        let pill = |label: &str, active: bool| {
            let (bg, fg) = if active {
                (colors.green_tint, colors.green)
            } else {
                (colors.hover, colors.muted)
            };
            row()
                .h(px(20.))
                .px(px(7.))
                .gap(px(5.))
                .rounded_full()
                .bg(rgb(bg))
                .text_size(px(crate::theme::scaled_ui(11.)))
                .text_color(rgb(fg))
                .child(div().size(px(5.)).rounded_full().bg(rgb(fg)))
                .child(label.to_string())
        };
        let telemetry = crate::ztk::load_telemetry(None);
        let savings_note = (telemetry.all_time.runs > 0).then(|| {
            format!(
                "Saved ~{} tokens across {} commands ({:.1}% reduction)",
                super::side::compact_tokens_label(telemetry.all_time.saved_tokens()),
                telemetry.all_time.runs,
                telemetry.all_time.reduction_pct(),
            )
        });
        let copy_id: ElementId = "copy-ztk-install".into();
        let copied = super::md::recently_copied(&copy_id);

        col()
            .w(px(PAGE))
            .rounded(px(12.))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.row_border))
            .px_4()
            .py(px(12.))
            .gap(px(10.))
            .child(
                row()
                    .gap_3()
                    .items_center()
                    .child(
                        row()
                            .size(px(30.))
                            .flex_shrink_0()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(rgb(if enabled { colors.green_tint } else { colors.hover }))
                            .child(
                                icon(crate::icons::Glyph::Zap)
                                    .size(px(15.))
                                    .text_color(rgb(if enabled { colors.green } else { colors.muted })),
                            ),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(14.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text))
                                            .child("ztk Shell Compression"),
                                    )
                                    .child(
                                        row()
                                            .h(px(19.))
                                            .px(px(7.))
                                            .rounded_full()
                                            .bg(rgb(version_badge.1))
                                            .text_size(px(crate::theme::scaled_ui(11.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(version_badge.2))
                                            .child(version_badge.0),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(crate::theme::scaled_ui(12.5)))
                                    .text_color(rgb(colors.muted))
                                    .child("Compress verbose git, test, and search output before it enters the LLM context window."),
                            ),
                    )
                    .child(if installed {
                        Switch::new("pref-ztk-compression")
                            .checked(self.settings.ztk_compression)
                            .on_click(cx.listener(|s, checked: &bool, _, cx| {
                                s.set_ztk_compression(*checked, cx);
                            }))
                            .into_any_element()
                    } else {
                        row()
                            .id(copy_id.clone())
                            .h(px(26.))
                            .px(px(10.))
                            .gap(px(6.))
                            .rounded(px(7.))
                            .bg(rgb(colors.selected))
                            .border_1()
                            .border_color(rgb(colors.border))
                            .cursor_pointer()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .text_color(rgb(if copied { colors.green } else { colors.text }))
                            .hover(|s| s.bg(rgb(colors.hover)))
                            .child(icon(if copied { IconName::Check } else { IconName::Copy }).size(px(12.)))
                            .child(if copied { "Copied brew command" } else { "Copy install" })
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(crate::ztk::INSTALL_COMMAND.to_string()));
                                super::md::mark_copied(copy_id.clone(), cx);
                            }))
                            .into_any_element()
                    }),
            )
            .child(
                row()
                    .gap(px(6.))
                    .flex_wrap()
                    .child(pill("Claude · PreToolUse hook", self.ztk_status.claude_hook))
                    .child(pill("Gemini · BeforeTool hook", self.ztk_status.gemini_hook))
                    .child(pill("Codex · Chat session guidance", enabled)),
            )
            .when_some(savings_note, |s, note| {
                s.child(
                    div()
                        .font_family(mono())
                        .text_size(px(crate::theme::scaled_mono(11.)))
                        .text_color(rgb(colors.muted))
                        .child(note),
                )
            })
            .when_some(self.ztk_error.clone(), |s, err| {
                s.child(
                    div()
                        .text_size(px(crate::theme::scaled_ui(11.5)))
                        .text_color(rgb(colors.red))
                        .child(err),
                )
            })
    }

    pub(super) fn refresh_revisit_status(&mut self) {
        self.revisit_status =
            crate::revisit::detect(None, self.settings.revisit_ui_script.as_deref());
    }

    pub(super) fn set_revisit_ui(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.refresh_revisit_status();
        self.settings.revisit_ui = enabled;
        let _ = self.settings.save();
        self.reconnect_idle_sessions(cx);
        cx.notify();
    }

    pub(super) fn set_project_mcp_enabled(
        &mut self,
        mcp_id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.current_project().path.clone() else {
            return;
        };
        let before = self.settings.project_disabled_mcps.clone();
        self.settings.set_mcp_enabled_for(&project, mcp_id, enabled);
        if self.settings.save().is_err() {
            self.settings.project_disabled_mcps = before;
            return;
        }
        self.reconnect_idle_sessions(cx);
        cx.notify();
    }

    pub(super) fn allow_git_push_pr_on(&self) -> bool {
        self.settings.allow_git_push_pr == Some(true)
    }

    pub(super) fn set_allow_git_push_pr(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings.allow_git_push_pr = enabled.then_some(true);
        let _ = self.settings.save();
        self.reconnect_idle_sessions(cx);
        cx.notify();
    }

    pub(super) fn codebase_indexer_on(&self) -> bool {
        self.settings.codebase_indexer_enabled()
    }

    pub(super) fn set_codebase_indexer(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings.codebase_indexer = (!enabled).then_some(false);
        let _ = self.settings.save();
        self.reconnect_idle_sessions(cx);
        cx.notify();
    }

    fn codebase_index_section(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        let enabled = self.codebase_indexer_on();
        let status_badge = if enabled {
            ("Active", colors.green_tint, colors.green)
        } else {
            ("Off", colors.hover, colors.muted)
        };
        let status_pill = |label: String, bg: u32, fg: u32| {
            row()
                .h(px(20.))
                .px(px(7.))
                .gap(px(5.))
                .rounded_full()
                .bg(rgb(bg))
                .text_size(px(crate::theme::scaled_ui(11.)))
                .text_color(rgb(fg))
                .child(div().size(px(5.)).rounded_full().bg(rgb(fg)))
                .child(label)
        };
        let pill = |label: &str, active: bool| {
            let (bg, fg) = if active {
                (colors.green_tint, colors.green)
            } else {
                (colors.hover, colors.muted)
            };
            status_pill(label.to_string(), bg, fg)
        };
        let (project_label, project_bg, project_fg) = match self.current_project().path.as_deref() {
            Some(root) => {
                let rep = crate::codebase_index::cached_evaluate_project(root);
                match rep.verdict {
                    crate::codebase_index::IndexVerdict::Fresh { docs_count } => (
                        format!("Project · Indexed ({docs_count} docs · {}% drift)", rep.drift_pct),
                        if enabled { colors.green_tint } else { colors.hover },
                        if enabled { colors.green } else { colors.muted },
                    ),
                    crate::codebase_index::IndexVerdict::Stale { .. } => (
                        "Project · Needs re-index (100%)".to_string(),
                        if enabled { colors.amber_tint } else { colors.hover },
                        if enabled { colors.amber } else { colors.muted },
                    ),
                    crate::codebase_index::IndexVerdict::Eligible { .. } => (
                        "Project · Eligible".to_string(),
                        if enabled { colors.green_tint } else { colors.hover },
                        if enabled { colors.green } else { colors.muted },
                    ),
                    crate::codebase_index::IndexVerdict::Skip => (
                        "Project · Skipped (small repo)".to_string(),
                        colors.hover,
                        colors.muted,
                    ),
                }
            }
            None => ("Project · None".to_string(), colors.hover, colors.muted),
        };

        col()
            .w(px(PAGE))
            .rounded(px(12.))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.row_border))
            .px_4()
            .py(px(12.))
            .gap(px(10.))
            .child(
                row()
                    .gap_3()
                    .items_center()
                    .child(
                        row()
                            .size(px(30.))
                            .flex_shrink_0()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(rgb(if enabled { colors.green_tint } else { colors.hover }))
                            .child(
                                icon(crate::icons::Glyph::FileCode)
                                    .size(px(15.))
                                    .text_color(rgb(if enabled { colors.green } else { colors.muted })),
                            ),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(14.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text))
                                            .child("Codebase indexer"),
                                    )
                                    .child(
                                        row()
                                            .h(px(19.))
                                            .px(px(7.))
                                            .rounded_full()
                                            .bg(rgb(status_badge.1))
                                            .text_size(px(crate::theme::scaled_ui(11.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(status_badge.2))
                                            .child(status_badge.0),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(crate::theme::scaled_ui(12.5)))
                                    .text_color(rgb(colors.muted))
                                    .child("Evaluate large repositories locally and inject compact guidance when .codebase-indexer/docs/ exists."),
                            ),
                    )
                    .child(
                        div()
                            .debug_selector(|| "pref-codebase-indexer".into())
                            .child(
                                Switch::new("pref-codebase-indexer")
                                    .checked(enabled)
                                    .on_click(cx.listener(|s, checked: &bool, _, cx| {
                                        s.set_codebase_indexer(*checked, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                row()
                    .gap(px(6.))
                    .flex_wrap()
                    .child(pill("Native Rust engine", enabled))
                    .child(pill("Auto-eligibility gate", enabled))
                    .child(status_pill(project_label, project_bg, project_fg)),
            )
    }

    fn git_pr_section(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        let enabled = self.allow_git_push_pr_on();
        let status_badge = if enabled {
            ("Active", colors.green_tint, colors.green)
        } else {
            ("Off", colors.hover, colors.muted)
        };
        let pill = |label: &str, active: bool| {
            let (bg, fg) = if active {
                (colors.green_tint, colors.green)
            } else {
                (colors.hover, colors.muted)
            };
            row()
                .h(px(20.))
                .px(px(7.))
                .gap(px(5.))
                .rounded_full()
                .bg(rgb(bg))
                .text_size(px(crate::theme::scaled_ui(11.)))
                .text_color(rgb(fg))
                .child(div().size(px(5.)).rounded_full().bg(rgb(fg)))
                .child(label.to_string())
        };

        col()
            .w(px(PAGE))
            .rounded(px(12.))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.row_border))
            .px_4()
            .py(px(12.))
            .gap(px(10.))
            .child(
                row()
                    .gap_3()
                    .items_center()
                    .child(
                        row()
                            .size(px(30.))
                            .flex_shrink_0()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(rgb(if enabled { colors.green_tint } else { colors.hover }))
                            .child(
                                icon(crate::icons::Glyph::Branch)
                                    .size(px(15.))
                                    .text_color(rgb(if enabled { colors.green } else { colors.muted })),
                            ),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(14.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text))
                                            .child("Allow git push and PRs"),
                                    )
                                    .child(
                                        row()
                                            .h(px(19.))
                                            .px(px(7.))
                                            .rounded_full()
                                            .bg(rgb(status_badge.1))
                                            .text_size(px(crate::theme::scaled_ui(11.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(status_badge.2))
                                            .child(status_badge.0),
                                    ),
                            )
                                .child(
                                    div()
                                        .text_size(px(crate::theme::scaled_ui(12.5)))
                                        .text_color(rgb(colors.muted))
                                        .child("Override global AGENTS.md, CLAUDE.md, and GEMINI.md bans so threads can run feature-this / FT, git commit, git push, and gh pr. Folder rules always apply below."),
                                ),
                    )
                    .child(
                        div()
                            .debug_selector(|| "pref-git-push-pr".into())
                            .child(
                                Switch::new("pref-git-push-pr")
                                    .checked(enabled)
                                    .on_click(cx.listener(|s, checked: &bool, _, cx| {
                                        s.set_allow_git_push_pr(*checked, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                row()
                    .gap(px(6.))
                    .flex_wrap()
                    .child(pill("Auto + feature-this: ~/Documents/personal", true))
                    .child(pill("Add + commit only (no push): ~/Documents/work/codebases", false))
                    .child(pill("Claude · Codex · Gemini override", enabled)),
            )
    }

    fn accessibility_section(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        let trusted = crate::accessibility::is_trusted();
        let (badge_label, badge_bg, badge_fg) = if trusted {
            ("Granted", colors.green_tint, colors.green)
        } else {
            ("Not granted", colors.amber_tint, colors.amber)
        };
        col()
            .w(px(PAGE))
            .rounded(px(12.))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.row_border))
            .px_4()
            .py(px(12.))
            .gap(px(10.))
            .child(
                row()
                    .gap_3()
                    .items_center()
                    .child(
                        row()
                            .size(px(30.))
                            .flex_shrink_0()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(rgb(badge_bg))
                            .child(
                                icon(crate::icons::Glyph::ShieldCheck)
                                    .size(px(15.))
                                    .text_color(rgb(badge_fg)),
                            ),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(14.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text))
                                            .child("macOS Accessibility"),
                                    )
                                    .child(
                                        row()
                                            .h(px(19.))
                                            .px(px(7.))
                                            .rounded_full()
                                            .bg(rgb(badge_bg))
                                            .text_size(px(crate::theme::scaled_ui(11.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(badge_fg))
                                            .child(badge_label),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(crate::theme::scaled_ui(12.5)))
                                    .text_color(rgb(colors.muted))
                                    .child("Allows Chat and its workflows to interact with macOS apps and UI automation."),
                            ),
                    )
                    .child(
                        row()
                            .gap(px(6.))
                            .flex_shrink_0()
                            .when(!trusted, |r| {
                                r.child(
                                    Button::new("pref-grant-accessibility")
                                        .small()
                                        .primary()
                                        .label("Grant Access")
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            crate::accessibility::request_access();
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                Button::new("pref-refresh-accessibility")
                                    .small()
                                    .ghost()
                                    .label("Refresh")
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }

    fn revisit_section(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        let available = self.revisit_status.available();
        let enabled = self.settings.revisit_ui && available;
        let status_badge = if available {
            ("Ready", colors.green_tint, colors.green)
        } else {
            ("Not found", colors.amber_tint, colors.amber)
        };
        let pill = |label: &str, active: bool| {
            let (bg, fg) = if active {
                (colors.green_tint, colors.green)
            } else {
                (colors.hover, colors.muted)
            };
            row()
                .h(px(20.))
                .px(px(7.))
                .gap(px(5.))
                .rounded_full()
                .bg(rgb(bg))
                .text_size(px(crate::theme::scaled_ui(11.)))
                .text_color(rgb(fg))
                .child(div().size(px(5.)).rounded_full().bg(rgb(fg)))
                .child(label.to_string())
        };
        let path_note = if let Some(script) = &self.revisit_status.script {
            if self.revisit_status.database.is_some() {
                script.to_string_lossy().into_owned()
            } else {
                format!("Missing data/library.sqlite3 beside {}", script.display())
            }
        } else if let Some(custom) = &self.settings.revisit_ui_script {
            format!("Script not found at {}", custom.display())
        } else if let Some(default_path) = crate::revisit::default_script_path() {
            format!("Expected {}", default_path.display())
        } else {
            "Set revisit_ui_script in settings.json".to_string()
        };

        col()
            .w(px(PAGE))
            .rounded(px(12.))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.row_border))
            .px_4()
            .py(px(12.))
            .gap(px(10.))
            .child(
                row()
                    .gap_3()
                    .items_center()
                    .child(
                        row()
                            .size(px(30.))
                            .flex_shrink_0()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(rgb(if enabled { colors.green_tint } else { colors.hover }))
                            .child(
                                icon(IconName::Palette)
                                    .size(px(15.))
                                    .text_color(rgb(if enabled { colors.green } else { colors.muted })),
                            ),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(14.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text))
                                            .child("Revisit UI Library"),
                                    )
                                    .child(
                                        row()
                                            .h(px(19.))
                                            .px(px(7.))
                                            .rounded_full()
                                            .bg(rgb(status_badge.1))
                                            .text_size(px(crate::theme::scaled_ui(11.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(status_badge.2))
                                            .child(status_badge.0),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(crate::theme::scaled_ui(12.5)))
                                    .text_color(rgb(colors.muted))
                                    .child("Attach the local revisit-ui MCP server and design rule to new Claude Code and Codex threads."),
                            ),
                    )
                    .child(
                        Switch::new("pref-revisit-ui")
                            .checked(self.settings.revisit_ui)
                            .disabled(!available)
                            .on_click(cx.listener(|s, checked: &bool, _, cx| {
                                s.set_revisit_ui(*checked, cx);
                            })),
                    ),
            )
            .child(
                row()
                    .gap(px(6.))
                    .flex_wrap()
                    .child(pill("Claude · MCP + prompt rule", enabled))
                    .child(pill("Codex · MCP + developer rule", enabled))
                    .child(pill("Antigravity · Native MCP + rule", available))
                    .child(pill("Skill · revisit-ui", self.revisit_status.skill_installed)),
            )
            .child(
                div()
                    .font_family(mono())
                    .text_size(px(crate::theme::scaled_mono(11.)))
                    .text_color(rgb(colors.muted))
                    .child(path_note),
            )
    }

    fn project_mcp_section(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        let current = self.current_project();
        let project_path = current.path.as_deref();
        let has_project = project_path.is_some();
        let project_name = current.name.clone();
        let mcp_enabled = self
            .settings
            .is_mcp_enabled_for(project_path, crate::revisit::SERVER_NAME);
        let global_enabled = self.settings.revisit_ui_enabled() && self.revisit_status.available();
        let active = has_project && mcp_enabled && global_enabled;

        let status_badge = if !has_project {
            ("No project", colors.hover, colors.muted)
        } else if !self.settings.revisit_ui_enabled() {
            ("Global off", colors.hover, colors.muted)
        } else if mcp_enabled {
            ("Enabled", colors.green_tint, colors.green)
        } else {
            ("Disabled", colors.amber_tint, colors.amber)
        };

        let subtitle = if has_project {
            format!("Gate heavy MCP schemas for {project_name} without changing global defaults.")
        } else {
            "Select a project folder to configure per-project MCP servers.".to_string()
        };

        col()
            .w(px(PAGE))
            .rounded(px(12.))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.row_border))
            .px_4()
            .py(px(12.))
            .gap(px(10.))
            .child(
                row()
                    .gap_3()
                    .items_center()
                    .child(
                        row()
                            .size(px(30.))
                            .flex_shrink_0()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(rgb(if active { colors.green_tint } else { colors.hover }))
                            .child(
                                icon(IconName::Palette)
                                    .size(px(15.))
                                    .text_color(rgb(if active { colors.green } else { colors.muted })),
                            ),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(14.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text))
                                            .child("Revisit UI (revisit-ui)"),
                                    )
                                    .child(
                                        row()
                                            .h(px(19.))
                                            .px(px(7.))
                                            .rounded_full()
                                            .bg(rgb(status_badge.1))
                                            .text_size(px(crate::theme::scaled_ui(11.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(status_badge.2))
                                            .child(status_badge.0),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(crate::theme::scaled_ui(12.5)))
                                    .text_color(rgb(colors.muted))
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        Switch::new("pref-project-mcp-revisit-ui")
                            .checked(mcp_enabled)
                            .disabled(!has_project)
                            .on_click(cx.listener(|s, checked: &bool, _, cx| {
                                s.set_project_mcp_enabled(
                                    crate::revisit::SERVER_NAME,
                                    *checked,
                                    cx,
                                );
                            })),
                    ),
            )
    }

    fn agents_page(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        let can_remove = self.settings.agents.len() > 1;
        let list = col()
            .w(px(PAGE))
            .rounded(px(12.))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.row_border))
            .children(self.settings.agents.iter().enumerate().map(|(i, spec)| {
                self.agent_card_row(
                    colors,
                    i,
                    spec,
                    i + 1 == self.settings.agents.len(),
                    can_remove,
                    cx,
                )
            }));
        let missing_presets: Vec<AgentSpec> = AgentSpec::defaults()
            .into_iter()
            .filter(|preset| {
                !self
                    .settings
                    .agents
                    .iter()
                    .any(|agent| agent.same_agent_command(preset))
            })
            .collect();
        let can_add = !self.pref_agent_name.read(cx).value().trim().is_empty()
            && !self.pref_agent_command.read(cx).value().trim().is_empty();

        col()
            .w(px(PAGE))
            .child(card_section_header(colors, "Configured ACP agents"))
            .child(list)
            .when(!missing_presets.is_empty(), |s| {
                s.child(card_section_header(colors, "Add built-in agent")).child(
                    row().gap_2().flex_wrap().children(missing_presets.into_iter().enumerate().map(|(i, preset)| {
                        let command = if preset.args.is_empty() {
                            preset.command.clone()
                        } else {
                            format!("{} {}", preset.command, preset.args.join(" "))
                        };
                        row()
                            .id(("add-preset-agent", i))
                            .h(px(34.))
                            .px_3()
                            .gap_2()
                            .rounded(px(8.))
                            .bg(rgb(colors.panel))
                            .border_1()
                            .border_color(rgb(colors.border))
                            .cursor_pointer()
                            .tab_index(0)
                            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                            .hover(|s| s.bg(rgb(colors.hover)).border_color(rgb(colors.quiet)))
                            .focus(|s| s.bg(rgb(colors.hover)).border_color(rgb(colors.text)))
                            .child(icon(IconName::Plus).size(px(13.)).text_color(rgb(colors.muted)))
                            .child(icon(super::chrome::agent_glyph(Some(&preset))).size(px(14.)).text_color(rgb(colors.text)))
                            .child(div().text_size(px(crate::theme::scaled_ui(12.5))).text_color(rgb(colors.text)).child(preset.name.clone()))
                            .child(div().font_family(mono()).text_size(px(crate::theme::scaled_mono(11.))).text_color(rgb(colors.quiet)).child(command))
                            .on_click(cx.listener(move |s, _, _, cx| s.add_preset_agent(preset.clone(), cx)))
                    })),
                )
            })
            .child(card_section_header(colors, "Add custom ACP agent"))
            .child(
                col()
                    .w(px(PAGE))
                    .p_4()
                    .gap_3()
                    .rounded(px(12.))
                    .bg(rgb(colors.panel))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .child(
                        row()
                            .w_full()
                            .gap_3()
                            .child(
                                col()
                                    .debug_selector(|| "pref-agent-name".into())
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(label(colors, "Name").text_size(px(crate::theme::scaled_ui(11.5))))
                                    .child(gpui_component::input::Input::new(&self.pref_agent_name).small()),
                            )
                            .child(
                                col()
                                    .debug_selector(|| "pref-agent-command".into())
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(label(colors, "Command").text_size(px(crate::theme::scaled_ui(11.5))))
                                    .child(gpui_component::input::Input::new(&self.pref_agent_command).small()),
                            ),
                    )
                    .child(
                        row()
                            .w_full()
                            .items_end()
                            .gap_3()
                            .child(
                                col()
                                    .debug_selector(|| "pref-agent-args".into())
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(label(colors, "Arguments (optional)").text_size(px(crate::theme::scaled_ui(11.5))))
                                    .child(gpui_component::input::Input::new(&self.pref_agent_args).small()),
                            )
                            .child(
                                div().debug_selector(|| "add-custom-agent".into()).child(
                                    Button::new("add-custom-agent")
                                        .label("Add agent")
                                        .primary()
                                        .small()
                                        .disabled(!can_add)
                                        .on_click(cx.listener(|s, _, window, cx| {
                                            s.add_custom_agent(window, cx)
                                        })),
                                ),
                            ),
                    )
                    .child(
                        label(colors, "Any CLI that speaks Agent Client Protocol (ACP) on stdio can be added here.")
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .text_color(rgb(colors.quiet)),
                    ),
            )
            .when_some(self.claude_hook_row(colors, cx), |s, row| s.child(row))
            .child(card_section_header(colors, "Git, PRs & flows"))
            .child(self.git_pr_section(colors, cx))
            .child(card_section_header(colors, "Computer permissions"))
            .child(self.accessibility_section(colors, cx))
            .child(card_section_header(colors, "Shell compression (ztk)"))
            .child(self.ztk_section(colors, cx))
            .child(card_section_header(colors, "Design references (Revisit UI)"))
            .child(self.revisit_section(colors, cx))
            .child(card_section_header(colors, "Project MCP servers"))
            .child(self.project_mcp_section(colors, cx))
            .child(card_section_header(colors, "Codebase index"))
            .child(self.codebase_index_section(colors, cx))
    }

    fn apply_indentation(&mut self) {
        syntax::set_indentation(
            self.settings.tab_width.unwrap_or(syntax::DEFAULT_TAB_WIDTH),
            self.settings.indent_guides.unwrap_or(true),
        );
        // Open files hold their lines tab-expanded; read them again.
        for (path, view) in self.files.iter_mut() {
            *view = read_lines(path);
        }
    }

    fn set_tab_width(&mut self, width: usize, cx: &mut Context<Self>) {
        self.settings.tab_width = (width != syntax::DEFAULT_TAB_WIDTH).then_some(width);
        let _ = self.settings.save();
        self.apply_indentation();
        cx.notify();
    }

    fn set_indent_guides(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.indent_guides = (!on).then_some(false);
        let _ = self.settings.save();
        self.apply_indentation();
        cx.notify();
    }

    fn tab_width_picker(&self, cx: &mut Context<Self>) -> Div {
        let current = syntax::tab_width();
        TAB_WIDTHS.iter().fold(row().gap_4(), |row, &width| {
            row.child(
                Radio::new(("tab-width", width))
                    .label(width.to_string())
                    .checked(current == width)
                    .on_click(cx.listener(move |s, _, _, cx| s.set_tab_width(width, cx))),
            )
        })
    }

    fn indent_guides_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        row().child(Switch::new("indent-guides").checked(syntax::show_guides()).on_click(move |on, _, cx| {
            let on = *on;
            let _ = this.update(cx, |s, cx| s.set_indent_guides(on, cx));
        }))
    }

    fn set_notifications(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.notifications = (!on).then_some(false);
        if !on {
            self.toasts.clear();
        }
        let _ = self.settings.save();
        cx.notify();
    }

    fn notifications_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let on = self.settings.notifications_enabled();
        row().child(Switch::new("notifications").checked(on).on_click(move |on, _, cx| {
            let on = *on;
            let _ = this.update(cx, |s, cx| s.set_notifications(on, cx));
        }))
    }

    fn set_notification_category(&mut self, kind: NotificationKind, on: bool, cx: &mut Context<Self>) {
        self.settings.set_category_flag(kind, on);
        if !on {
            self.toasts.retain(|t| t.kind != kind);
        }
        let _ = self.settings.save();
        cx.notify();
    }

    fn set_notification_sound(
        &mut self,
        kind: NotificationKind,
        sound: NotificationSound,
        cx: &mut Context<Self>,
    ) {
        self.settings.set_sound_for(kind, sound);
        let _ = self.settings.save();
        crate::notify::play_sound(sound);
        cx.notify();
    }

    fn set_sound_when_focused(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.sound_when_focused = (!on).then_some(false);
        let _ = self.settings.save();
        cx.notify();
    }

    fn sound_when_focused_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let master = self.settings.notifications_enabled();
        let on = self.settings.sound_when_focused_enabled();
        row().child(
            Switch::new("sound-when-focused")
                .checked(on)
                .disabled(!master)
                .on_click(move |on, _, cx| {
                    let on = *on;
                    let _ = this.update(cx, |s, cx| s.set_sound_when_focused(on, cx));
                }),
        )
    }

    fn notification_category_control(&self, kind: NotificationKind, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let master = self.settings.notifications_enabled();
        let cat_on = self.settings.category_flag(kind);
        let active = master && cat_on;
        let sound = self.settings.sound_for(kind);
        let can_preview = active && sound != NotificationSound::None;
        let (anchor, button_id, preview_id, switch_id) = match kind {
            NotificationKind::Done => (
                "pref-sound-done",
                "pref-sound-done-button",
                "pref-sound-done-preview",
                "notify-done",
            ),
            NotificationKind::Attention => (
                "pref-sound-attention",
                "pref-sound-attention-button",
                "pref-sound-attention-preview",
                "notify-attention",
            ),
            NotificationKind::Error => (
                "pref-sound-error",
                "pref-sound-error-button",
                "pref-sound-error-preview",
                "notify-errors",
            ),
        };
        let sound_picker = if active {
            self.popover_trigger(
                anchor,
                picker_sized(
                    colors,
                    button_id,
                    128.,
                    crate::theme::ui_font(),
                    sound.label().into(),
                ),
                Corner::TopRight,
                190.,
                None,
                move |s, weak, _| {
                    let current = s.settings.sound_for(kind);
                    let default_sound = kind.default_sound();
                    let make_item = |choice: NotificationSound| {
                        let weak = weak.clone();
                        let label = if choice == default_sound {
                            format!("{} (Default)", choice.label())
                        } else {
                            choice.label().to_string()
                        };
                        MenuEntry::Item(
                            Item::new(label)
                                .checked(current == choice)
                                .on_click(move |_, cx| {
                                    let _ = weak.update(cx, |s, cx| {
                                        s.set_notification_sound(kind, choice, cx)
                                    });
                                }),
                        )
                    };
                    let mut entries = Vec::with_capacity(NotificationSound::ALL.len() + 4);
                    entries.push(make_item(NotificationSound::None));
                    entries.push(MenuEntry::Separator);
                    entries.push(MenuEntry::Label("Studio".into()));
                    entries.extend(NotificationSound::STUDIO.into_iter().map(&make_item));
                    entries.push(MenuEntry::Separator);
                    entries.push(MenuEntry::Label("macOS".into()));
                    entries.extend(NotificationSound::SYSTEM.into_iter().map(&make_item));
                    entries
                },
                cx,
            )
            .into_any_element()
        } else {
            row()
                .id(button_id)
                .h(px(28.))
                .w(px(128.))
                .pl(px(10.))
                .pr(px(8.))
                .gap_2()
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(colors.border))
                .opacity(0.45)
                .child(one_line(sound.label(), 18.).flex_1().min_w_0())
                .child(
                    icon(IconName::ChevronsUpDown)
                        .size(px(13.))
                        .text_color(rgb(colors.muted)),
                )
                .into_any_element()
        };

        let this = cx.weak_entity();
        row()
            .w(px(CONTROL))
            .justify_end()
            .gap(px(6.))
            .child(
                row()
                    .id(preview_id)
                    .debug_selector(move || preview_id.into())
                    .size(px(28.))
                    .flex_shrink_0()
                    .justify_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .when(can_preview, |s| {
                        s.cursor_pointer()
                            .text_color(rgb(colors.muted))
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                            .tooltip(|w, cx| {
                                gpui_component::tooltip::Tooltip::new("Preview sound").build(w, cx)
                            })
                            .on_click(cx.listener(move |_, _, _, _| {
                                crate::notify::play_sound(sound);
                            }))
                    })
                    .when(!can_preview, |s| {
                        s.opacity(0.35).text_color(rgb(colors.quiet))
                    })
                    .child(icon(crate::icons::Glyph::Play).size(px(11.))),
            )
            .child(sound_picker)
            .child(
                Switch::new(switch_id)
                    .checked(cat_on)
                    .disabled(!master)
                    .on_click(move |on, _, cx| {
                        let on = *on;
                        let _ = this.update(cx, |s, cx| s.set_notification_category(kind, on, cx));
                    }),
            )
    }

    pub(super) fn set_missions(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.missions = on.then_some(true);
        let _ = self.settings.save();
        if !on {
            self.close_mission(cx);
        }
        cx.notify();
    }

    fn missions_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        row().child(Switch::new("missions").checked(self.missions_on()).on_click(move |on, _, cx| {
            let on = *on;
            let _ = this.update(cx, |s, cx| s.set_missions(on, cx));
        }))
    }

    pub(super) fn snow_on(&self) -> bool {
        self.settings.snow == Some(true)
    }

    pub(super) fn set_snow(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.snow = on.then_some(true);
        let _ = self.settings.save();
        cx.notify();
    }

    pub(super) fn shooting_stars_on(&self) -> bool {
        self.settings.shooting_stars == Some(true)
    }

    pub(super) fn glass_on(&self) -> bool {
        self.settings.glass != Some(false)
    }

    pub(super) fn set_glass(&mut self, on: bool, window: &Window, cx: &mut Context<Self>) {
        self.settings.glass = (!on).then_some(false);
        let _ = self.settings.save();
        crate::theme::set_glass(on, window, cx);
        cx.notify();
    }

    fn glass_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        row().child(Switch::new("glass").checked(self.glass_on()).on_click(move |on, window, cx| {
            let on = *on;
            let _ = this.update(cx, |s, cx| s.set_glass(on, window, cx));
        }))
    }

    pub(super) fn set_shooting_stars(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.shooting_stars = on.then_some(true);
        let _ = self.settings.save();
        cx.notify();
    }

    pub(super) fn auto_approve_read_only_on(&self) -> bool {
        self.settings.auto_approve_read_only_enabled()
    }

    pub(super) fn set_auto_approve_read_only(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.auto_approve_read_only = (!on).then_some(false);
        let _ = self.settings.save();
        cx.notify();
    }

    fn auto_approve_read_only_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        row().child(
            Switch::new("auto-approve-read-only")
                .checked(self.auto_approve_read_only_on())
                .on_click(move |on, _, cx| {
                    let on = *on;
                    let _ = this.update(cx, |s, cx| s.set_auto_approve_read_only(on, cx));
                }),
        )
    }

    pub(super) fn auto_handoff_on(&self) -> bool {
        self.settings.auto_handoff_enabled()
    }

    pub(super) fn set_auto_handoff(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.auto_handoff = (!on).then_some(false);
        let _ = self.settings.save();
        cx.notify();
    }

    fn auto_handoff_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        row().child(Switch::new("auto-handoff").checked(self.auto_handoff_on()).on_click(move |on, _, cx| {
            let on = *on;
            let _ = this.update(cx, |s, cx| s.set_auto_handoff(on, cx));
        }))
    }

    fn token_efficiency_switch(
        &self,
        id: &'static str,
        checked: bool,
        apply: fn(&mut Settings, bool),
        reconnect: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let this = cx.weak_entity();
        row().child(Switch::new(id).checked(checked).on_click(move |on, _, cx| {
            let on = *on;
            let _ = this.update(cx, |s, cx| {
                apply(&mut s.settings, on);
                let _ = s.settings.save();
                if reconnect {
                    s.reconnect_idle_sessions(cx);
                }
                cx.notify();
            });
        }))
    }

    fn format_token_cap(tokens: u64) -> String {
        if tokens.is_multiple_of(1_000) {
            format!("{}K", tokens / 1_000)
        } else {
            tokens.to_string()
        }
    }

    fn set_auto_handoff_tokens(&mut self, tokens: Option<u64>, cx: &mut Context<Self>) {
        self.settings.auto_handoff_tokens = tokens;
        let _ = self.settings.save();
        cx.notify();
    }

    fn auto_handoff_tokens_picker(&self, cx: &mut Context<Self>) -> Div {
        const CAPS: &[u64] = &[150_000, 200_000, 250_000, 350_000, 500_000, 750_000];
        let colors = palette(cx);
        let current = self.settings.effective_auto_handoff_tokens();
        let label = Self::format_token_cap(current);
        self.popover_trigger(
            "pref-auto-handoff-tokens",
            picker(colors, "pref-auto-handoff-tokens-button", crate::theme::ui_font(), label.into()),
            Corner::TopRight,
            CONTROL,
            None,
            |s, weak, _| {
                let active = s.settings.effective_auto_handoff_tokens();
                CAPS.iter()
                    .map(|&cap| {
                        let weak = weak.clone();
                        let label = if cap == crate::settings::DEFAULT_AUTO_HANDOFF_TOKENS {
                            format!("{} (Default)", Self::format_token_cap(cap))
                        } else {
                            Self::format_token_cap(cap)
                        };
                        let stored = (cap != crate::settings::DEFAULT_AUTO_HANDOFF_TOKENS).then_some(cap);
                        MenuEntry::Item(Item::new(label).checked(active == cap).on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.set_auto_handoff_tokens(stored, cx));
                        }))
                    })
                    .collect()
            },
            cx,
        )
    }

    pub(super) fn toggle_snow(&mut self, cx: &mut Context<Self>) {
        self.set_snow(!self.snow_on(), cx);
    }

    fn snow_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        row().child(Switch::new("snow").checked(self.snow_on()).on_click(move |on, _, cx| {
            let on = *on;
            let _ = this.update(cx, |s, cx| s.set_snow(on, cx));
        }))
    }

    pub(super) fn toggle_shooting_stars(&mut self, cx: &mut Context<Self>) {
        self.set_shooting_stars(!self.shooting_stars_on(), cx);
    }

    fn shooting_stars_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        row().child(
            Switch::new("shooting-stars")
                .checked(self.shooting_stars_on())
                .on_click(move |on, _, cx| {
                    let on = *on;
                    let _ = this.update(cx, |s, cx| s.set_shooting_stars(on, cx));
                }),
        )
    }

    fn set_follow_up_mode(&mut self, mode: FollowUpMode, cx: &mut Context<Self>) {
        self.settings.follow_up_mode = mode;
        let _ = self.settings.save();
        cx.notify();
    }

    fn follow_up_picker(&self, cx: &mut Context<Self>) -> Div {
        let mode = self.settings.follow_up_mode;
        row()
            .gap_4()
            .child(
                Radio::new("follow-up-queue")
                    .label("Queue")
                    .checked(mode == FollowUpMode::Queue)
                    .on_click(cx.listener(|s, _, _, cx| s.set_follow_up_mode(FollowUpMode::Queue, cx))),
            )
            .child(
                Radio::new("follow-up-steer")
                    .label("Steer")
                    .checked(mode == FollowUpMode::Steer)
                    .on_click(cx.listener(|s, _, _, cx| s.set_follow_up_mode(FollowUpMode::Steer, cx))),
            )
    }

    fn set_activity(&mut self, mode: ActivityMode, cx: &mut Context<Self>) {
        self.settings.activity = mode;
        let _ = self.settings.save();
        cx.notify();
    }

    fn activity_picker(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let label = ACTIVITY_MODES.iter().find(|(m, _)| *m == self.settings.activity).map_or("", |(_, n)| *n);
        self.popover_trigger(
            "pref-activity",
            picker(colors, "pref-activity-button", crate::theme::ui_font(), label.into()),
            Corner::TopRight,
            CONTROL,
            None,
            |s, weak, _| {
                ACTIVITY_MODES
                    .iter()
                    .map(|&(mode, name)| {
                        let weak = weak.clone();
                        MenuEntry::Item(Item::new(name).checked(s.settings.activity == mode).on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.set_activity(mode, cx));
                        }))
                    })
                    .collect()
            },
            cx,
        )
    }

    /// The menu for one font: a default, suggestions that are installed, then everything.
    fn font_menu(&self, role: FontRole, weak: WeakEntity<Workspace>, cx: &App) -> Vec<MenuEntry> {
        let names = self.font_names.get_or_init(|| {
            let mut names: Vec<String> = cx.text_system().all_font_names().into_iter().filter(|n| !n.starts_with('.')).collect();
            names.sort_by_key(|n| n.to_lowercase());
            names.dedup();
            names
        });
        let current = match role {
            FontRole::Ui => self.settings.ui_font.clone(),
            FontRole::Mono => self.settings.mono_font.clone(),
        };
        let item = |label: String, family: Option<String>, preview: Option<String>| {
            let weak = weak.clone();
            let checked = current == family;
            let item = Item::new(label).checked(checked).on_click(move |_, cx| {
                let family = family.clone();
                let _ = weak.update(cx, |s, cx| s.set_font(role, family, cx));
            });
            // Suggestions preview themselves; the full list doesn't, as loading
            // every installed family just to open a menu is slow.
            MenuEntry::Item(match preview {
                Some(f) => item.font(f),
                None => item,
            })
        };
        let (def_ui, def_mono) = crate::theme::default_fonts(cx);
        let (default, default_family, suggested) = match role {
            FontRole::Ui => (
                if def_ui == SYSTEM_UI { "System default".to_string() } else { format!("{def_ui} (default)") },
                def_ui,
                SUGGESTED_UI,
            ),
            FontRole::Mono => (format!("{def_mono} (default)"), def_mono, SUGGESTED_MONO),
        };
        let mut out = vec![item(default, None, Some(default_family.into()))];
        if role == FontRole::Ui && def_ui != SYSTEM_UI {
            out.push(item("System (SF Pro)".into(), Some(SYSTEM_UI.into()), Some(SYSTEM_UI.into())));
        }
        let installed: Vec<&str> = suggested.iter().copied().filter(|f| *f != default_family && names.iter().any(|n| n == f)).collect();
        if !installed.is_empty() {
            out.push(MenuEntry::Label("Suggested".into()));
            out.extend(installed.into_iter().map(|f| item(f.into(), Some(f.into()), Some(f.into()))));
        }
        out.push(MenuEntry::Separator);
        out.push(MenuEntry::Label("All installed fonts".into()));
        out.extend(names.iter().map(|n| item(n.clone(), Some(n.clone()), None)));
        out
    }

    fn font_picker(&self, role: FontRole, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let (def_ui, def_mono) = crate::theme::default_fonts(cx);
        let (anchor, id, family, label) = match role {
            FontRole::Ui => (
                "pref-ui-font",
                "pref-ui-font-button",
                crate::theme::ui_font(),
                self.settings.ui_font.clone().unwrap_or_else(|| {
                    if def_ui == SYSTEM_UI { "System default".into() } else { format!("{def_ui} (default)") }
                }),
            ),
            FontRole::Mono => (
                "pref-mono-font",
                "pref-mono-font-button",
                mono(),
                self.settings.mono_font.clone().unwrap_or_else(|| format!("{def_mono} (default)")),
            ),
        };
        self.popover_trigger(
            anchor,
            picker(colors, id, family, label.into()),
            Corner::TopRight,
            300.,
            Some("Search fonts…"),
            move |s, weak, cx| s.font_menu(role, weak, cx),
            cx,
        )
    }

    /// Prose in the interface font and highlighted code in the code font.
    fn font_preview(&self, colors: Palette) -> Div {
        let styles = syntax::cached("rust", SAMPLE);
        let code = syntax::lines(SAMPLE).into_iter().enumerate().map(|(n, line)| {
            let marks = styles.as_ref().and_then(|s| s.line(colors.dark, n)).cloned().unwrap_or_default();
            div().whitespace_nowrap().child(StyledText::new(line).with_highlights(marks))
        });
        col()
            .mt_5()
            .w(px(PAGE))
            .p_4()
            .gap_3()
            .rounded(px(colors.corner(8.)))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.row_border))
            .child(label(colors, "Preview"))
            .child(
                div()
                    .w(px(PAGE - 34.))
                    .line_height(relative(1.55))
                    .child("The chat tab stays pinned; files and diffs open beside it. Opening one that is already open focuses its tab."),
            )
            .child(
                div()
                    .p_3()
                    .rounded(px(colors.corner(6.)))
                    .bg(rgb(colors.background))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .font_family(mono())
                    .text_size(px(crate::theme::mono_size()))
                    .line_height(relative(1.5))
                    .text_color(rgb(colors.code))
                    .children(code),
            )
    }

    /// Every setting, in the order the pages list them.
    fn pref_rows(&self, cx: &mut Context<Self>) -> Vec<Row> {
        use Section::*;
        let row = |section, group, title, description: &str, control: AnyElement| Row {
            section,
            group,
            title,
            description: description.to_string().into(),
            control,
        };
        let handoff_cap = Self::format_token_cap(self.settings.effective_auto_handoff_tokens());
        let handoff_note = format!(
            "Hands off to a fresh thread with a compact digest at {handoff_cap} tokens or 75% of the context window, whichever comes first."
        );
        vec![
            row(
                Appearance,
                "Theme",
                "Appearance",
                "Follow macOS or pin Chat to Light or Dark mode.",
                self.appearance_mode_pill(cx).into_any_element(),
            ),
            row(
                Appearance,
                "Theme",
                "Light palette",
                "Used when Chat is in light mode.",
                self.light_theme_preset_picker(cx).into_any_element(),
            ),
            row(
                Appearance,
                "Theme",
                "Dark palette",
                "Used when Chat is in dark mode.",
                self.theme_preset_picker(cx).into_any_element(),
            ),
            row(
                Appearance,
                "Theme",
                "Glass",
                "In dark mode, blur the desktop behind Chat and let it show softly through the sidebar and panes.",
                self.glass_switch(cx).into_any_element(),
            ),
            row(
                Appearance,
                "Theme",
                "Snow",
                "Gentle snowfall across the chat pane with a frosted drift along the composer.",
                self.snow_switch(cx).into_any_element(),
            ),
            row(
                Appearance,
                "Theme",
                "Shooting stars",
                "Twinkling starfield and occasional shooting stars across the chat pane.",
                self.shooting_stars_switch(cx).into_any_element(),
            ),
            row(
                Appearance,
                "Fonts",
                "Monospace-first UI",
                "Use the code font across the interface for a compact manpage feel.",
                self.monospace_ui_switch(cx).into_any_element(),
            ),
            row(
                Appearance,
                "Fonts",
                "Interface font",
                "Everything outside code: the transcript, menus, tabs and panels.",
                self.font_picker(FontRole::Ui, cx).into_any_element(),
            ),
            row(
                Appearance,
                "Fonts",
                "Code font",
                "Code blocks in replies, open files, diffs and paths.",
                self.font_picker(FontRole::Mono, cx).into_any_element(),
            ),
            row(
                Appearance,
                "Fonts",
                "Interface font size",
                "The base size for chat text, controls, menus, tabs and panels.",
                self.font_size_picker(FontRole::Ui, cx).into_any_element(),
            ),
            row(
                Appearance,
                "Fonts",
                "Code font size",
                "The base size for code, paths and chip-style inlays.",
                self.font_size_picker(FontRole::Mono, cx).into_any_element(),
            ),
            row(
                Editor,
                "Code",
                "Tab width",
                "How many columns a tab character spans in open files, diffs and code blocks.",
                self.tab_width_picker(cx).into_any_element(),
            ),
            row(
                Editor,
                "Code",
                "Indent guides",
                "Faint vertical lines at each indent level in open files and diffs.",
                self.indent_guides_switch(cx).into_any_element(),
            ),
            row(
                Chat,
                "Messages",
                "While the agent is working",
                "On iPhone, Queue waits for the current turn and Steer sends to a supported running turn. On Mac, Return queues and ⌘Return steers explicitly.",
                self.follow_up_picker(cx).into_any_element(),
            ),
            row(
                Chat,
                "Messages",
                "Thinking and tool calls",
                "Summary shows them while the agent works, then folds them into one line at the end of the turn. Edits stay listed either way.",
                self.activity_picker(cx).into_any_element(),
            ),
            row(
                Chat,
                "Notifications",
                "Notifications",
                "Alert you when background turns finish, need permission or answers, or fail. Click any banner or toast to open the thread.",
                self.notifications_switch(cx).into_any_element(),
            ),
            row(
                Chat,
                "Notifications",
                "Turn finished",
                "Notify and play a chime when an agent completes a turn.",
                self.notification_category_control(NotificationKind::Done, cx)
                    .into_any_element(),
            ),
            row(
                Chat,
                "Notifications",
                "Needs attention",
                "Notify and play an alert when an agent pauses on a permission prompt or asks a question.",
                self.notification_category_control(NotificationKind::Attention, cx)
                    .into_any_element(),
            ),
            row(
                Chat,
                "Notifications",
                "Errors",
                "Notify and play an alert when a turn fails or an agent disconnects mid-turn.",
                self.notification_category_control(NotificationKind::Error, cx)
                    .into_any_element(),
            ),
            row(
                Chat,
                "Notifications",
                "Play sounds on active thread",
                "Still play the category sound when the thread is open in front of you, while suppressing duplicate banners and toasts.",
                self.sound_when_focused_switch(cx).into_any_element(),
            ),
            row(
                Chat,
                "Permissions",
                "Auto-approve read-only tools",
                "Automatically allow non-mutating file reads and searches without prompting. Edits and shell commands still ask unless you enable Allow all for a thread.",
                self.auto_approve_read_only_switch(cx).into_any_element(),
            ),
            row(
                Chat,
                "Context",
                "Auto-handoff at context limit",
                &handoff_note,
                self.auto_handoff_switch(cx).into_any_element(),
            ),
            row(
                Chat,
                "Context",
                "Auto-handoff token cap",
                "Maximum context tokens before auto-handoff triggers (clamped between 50K and 1000K).",
                self.auto_handoff_tokens_picker(cx).into_any_element(),
            ),
            row(
                Chat,
                "Token Efficiency",
                "Single-meta-tool MCP proxy",
                "Route MCP servers through a single opt-in meta-tool proxy to save tool-schema tokens.",
                self.token_efficiency_switch(
                    "pref-mcp-proxy",
                    self.settings.mcp_proxy,
                    |s, on| s.mcp_proxy = on,
                    true,
                    cx,
                )
                .into_any_element(),
            ),
            row(
                Chat,
                "Token Efficiency",
                "Output spill firewall",
                "Summarize or spill oversized tool outputs to disk instead of flooding context.",
                self.token_efficiency_switch(
                    "pref-spill-firewall",
                    self.settings.spill_firewall,
                    |s, on| s.spill_firewall = on,
                    false,
                    cx,
                )
                .into_any_element(),
            ),
            row(
                Chat,
                "Token Efficiency",
                "Surgical pre-flight injection",
                "Pre-inject mentioned symbols, diagnostics, and diffs before a turn starts.",
                self.token_efficiency_switch(
                    "pref-surgical-preflight",
                    self.settings.surgical_preflight,
                    |s, on| s.surgical_preflight = on,
                    false,
                    cx,
                )
                .into_any_element(),
            ),
            row(
                Chat,
                "Token Efficiency",
                "Zero-token shadow verifier",
                "Run zero-token post-edit verification checks automatically.",
                self.token_efficiency_switch(
                    "pref-shadow-verifier",
                    self.settings.shadow_verifier,
                    |s, on| s.shadow_verifier = on,
                    false,
                    cx,
                )
                .into_any_element(),
            ),
            row(
                Chat,
                "Missions",
                "Missions",
                "Tiny memory games that arrive in the status bar's mail icon now and then while agents work, such as remembering a PIN until a few turns later.",
                self.missions_switch(cx).into_any_element(),
            ),
        ]
    }

    /// The sidebar: search, then a row per section.
    fn prefs_sidebar(&self, searching: bool, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let mut nav = col().px_2().gap(px(2.));
        for section in Section::ALL {
            let on = !searching && self.prefs_section == section;
            nav = nav.child(
                row()
                    .id(SharedString::from(format!("prefs-section-{}", section.title())))
                    .debug_selector(move || format!("prefs-section-{}", section.title()))
                    .h(px(30.))
                    .px_2()
                    .gap_2()
                    .rounded(px(colors.corner(6.)))
                    .cursor_pointer()
                    .text_color(rgb(if on { colors.text } else { colors.muted }))
                    .when(on, |s| s.bg(rgb(colors.selected)))
                    .when(!on, |s| s.hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text))))
                    .child(icon(section.icon()).size(px(14.)).text_color(rgb(if on { colors.blue } else { colors.muted })))
                    .child(section.title())
                    .on_click(cx.listener(move |s, _, window, cx| s.show_prefs_section(section, window, cx))),
            );
        }
        col()
            .w(px(SIDEBAR))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(colors.chrome))
            .border_r_1()
            .border_color(rgb(colors.border))
            .child(
                div().p_3().child(
                    gpui_component::input::Input::new(&self.prefs_search)
                        .small()
                        .prefix(icon(IconName::Search).text_color(rgb(colors.muted)))
                        .cleanable(true),
                ),
            )
            .child(nav)
            .child(div().flex_1())
            .child(
                row()
                    .mx_3()
                    .py_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(rgb(colors.border))
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.quiet))
                    .child(Kbd::new(Keystroke::parse("escape").expect("valid keystroke")))
                    .child("to close"),
            )
    }

    pub(super) fn preferences_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let query = self.prefs_search.read(cx).value().trim().to_lowercase();
        let searching = !query.is_empty();
        let rows = self.pref_rows(cx);
        let title = |text: String| div().pt_1().text_size(px(crate::theme::scaled_ui(20.))).font_weight(FontWeight::SEMIBOLD).child(text);
        let mut page = col().w(px(PAGE));
        if searching {
            let found: Vec<Row> = rows.into_iter().filter(|r| r.matches(&query)).collect();
            page = page.child(title("Search results".into()));
            if found.is_empty() {
                page = page.child(label(colors, format!("No settings match “{query}”.")).pt_4());
            }
            let mut last = None;
            for r in found {
                if last != Some(r.section) {
                    last = Some(r.section);
                    page = page.child(group(colors, &format!("{} · {}", r.section.title(), r.group)));
                }
                page = page.child(setting(colors, r.title, &r.description, r.control));
            }
        } else {
            let section = self.prefs_section;
            page = page.child(title(section.title().into()));
            let mut last = None;
            let mut gallery_shown = false;
            for r in rows.into_iter().filter(|r| r.section == section) {
                if last != Some(r.group) {
                    if section == Section::Appearance && last == Some("Theme") && !gallery_shown {
                        page = page.child(self.theme_gallery(colors, cx));
                        gallery_shown = true;
                    }
                    last = Some(r.group);
                    page = page.child(group(colors, r.group));
                }
                page = page.child(setting(colors, r.title, &r.description, r.control));
            }
            if section == Section::Appearance && !gallery_shown {
                page = page.child(self.theme_gallery(colors, cx));
            }
            if section == Section::Appearance {
                let customised = self.settings.ui_font.is_some()
                    || self.settings.mono_font.is_some()
                    || self.settings.ui_font_size.is_some()
                    || self.settings.mono_font_size.is_some();
                page = page.child(self.font_preview(colors)).child(row().pt_4().child(div().flex_1()).when(customised, |s| {
                    s.child(
                        Button::new("reset-fonts")
                            .label("Restore defaults")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|s, _, _, cx| s.reset_typography(cx))),
                    )
                }));
            } else if section == Section::Agents {
                page = page.child(self.agents_page(colors, cx));
            }
        }
        let main = col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                row()
                    .h(px(48.))
                    .flex_shrink_0()
                    .pl(px(40.))
                    .pr_3()
                    .gap_2()
                    .child(div().flex_1())
                    .child(
                        Button::new("edit-settings-file")
                            .label("Edit in settings.json")
                            .outline()
                            .small()
                            .on_click(cx.listener(|s, _, w, cx| s.edit_settings_file(w, cx))),
                    )
                    .child(
                        Button::new("close-prefs")
                            .icon(IconName::Close)
                            .ghost()
                            .small()
                            .tooltip("Close · esc")
                            .on_click(cx.listener(|s, e: &ClickEvent, w, cx| {
                                s.close_prefs_from_click(!e.is_keyboard(), w, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .id("prefs-content")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.prefs_page_scroll)
                    .px(px(40.))
                    .pb(px(40.))
                    .child(page),
            );
        let scrim = div()
            .id("prefs-scrim")
            .debug_selector(|| "prefs-scrim".into())
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(colors.scrim))
            .track_focus(&self.prefs_focus)
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    s.close_prefs_immediately(w, cx);
                }
            }))
            // A click outside the dialog closes it.
            .on_mouse_down(MouseButton::Left, cx.listener(|s, _, w, cx| s.close_prefs(w, cx)))
            .child(
                div()
                    .w(px(SIDEBAR + PAGE + 80.))
                    .max_w(relative(0.94))
                    .h(px(640.))
                    .max_h(relative(0.92))
                    .child(motion::entrance_fill(
                        "preferences-dialog",
                        self.prefs_open,
                        if self.prefs_motion {
                            Surface::Dialog
                        } else {
                            Surface::Instant
                        },
                        row()
                            .id("preferences-dialog")
                            .debug_selector(|| "preferences-dialog".into())
                            .size_full()
                            .bg(rgb(colors.background))
                            .border_1()
                            .border_color(rgb(colors.border))
                            .rounded(px(colors.corner(12.)))
                            .when(!colors.is_opencode(), |s| s.shadow_xl())
                            .overflow_hidden()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(self.prefs_sidebar(searching, cx))
                            .child(main),
                    )),
            )
            .when(self.prefs_exiting, |s| {
                s.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
                )
            });
        div()
            .absolute()
            .inset_0()
            .child(motion::entrance_fill(
                "preferences-scrim",
                self.prefs_open,
                if self.prefs_motion {
                    Surface::Fade
                } else {
                    Surface::Instant
                },
                scrim,
            ))
            .into_any_element()
    }
}
