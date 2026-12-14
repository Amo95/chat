//! Shared semantic colors, carried over from Gitflow: quiet chrome frames a brighter
//! content surface, and tints carry state so color is never the only signal.
use gpui::*;
use gpui_component::{Theme, ThemeMode};
use std::cell::RefCell;

use crate::settings::{AppearanceMode, LightThemePreset, ThemePreset};

/// The platform's own interface font, used as fallback when Geist is absent.
pub const SYSTEM_UI: &str = ".SystemUIFont";
pub const DEFAULT_MONO: &str = "Menlo";
/// Preferred default pairing across all sections when installed.
pub const PREFERRED_UI: &str = "Geist";
pub const PREFERRED_MONO: &str = "Geist Mono";
pub const UI_SIZE: f32 = 13.;
pub const MONO_SIZE: f32 = 12.;

thread_local! {
    /// The interface and code fonts. Kept here rather than passed around because
    /// views read them deep inside list closures that have no `App` to ask;
    /// everything that draws runs on the one UI thread.
    static TYPOGRAPHY: RefCell<(SharedString, SharedString, f32, f32)> =
        RefCell::new((SYSTEM_UI.into(), DEFAULT_MONO.into(), UI_SIZE, MONO_SIZE));
    static DEFAULT_FONTS: std::cell::Cell<Option<(&'static str, &'static str)>> =
        const { std::cell::Cell::new(None) };
    static MONOSPACE_UI: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether the Glass setting is on. It only takes effect in dark mode on macOS.
    static GLASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// How much of the theme chrome covers the blurred desktop behind the window.
const GLASS_WINDOW_ALPHA: f32 = 0.78;
/// The main pane's extra tint over the window glass, so content reads clearly.
const GLASS_PANE_ALPHA: f32 = 0.5;
/// Cards such as the composer let a little glass through.
const GLASS_CARD_ALPHA: f32 = 0.62;
/// Frosted popovers and menus keep this much of their fill so the blur shows.
const GLASS_POPOVER_ALPHA: f32 = 0.72;
/// How far frosted surfaces blur what lies behind them, in logical pixels.
const FROST_SIGMA: f32 = 24.;

/// Resolve the default `(ui, mono)` font families for this machine, preferring
/// Geist and Geist Mono when installed and falling back to system defaults.
pub fn default_fonts(cx: &App) -> (&'static str, &'static str) {
    if let Some(pair) = DEFAULT_FONTS.get() {
        return pair;
    }
    let names = cx.text_system().all_font_names();
    let ui = if names.iter().any(|n| n == PREFERRED_UI) { PREFERRED_UI } else { SYSTEM_UI };
    let mono = if names.iter().any(|n| n == PREFERRED_MONO) { PREFERRED_MONO } else { DEFAULT_MONO };
    let pair = (ui, mono);
    DEFAULT_FONTS.set(Some(pair));
    pair
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BgGradient {
    pub angle: f32,
    pub from: u32,
    pub to: u32,
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// Optional subtle background gradient for atmospheric themes.
    pub gradient: Option<BgGradient>,
    /// Plain code, in One Dark's or One Light's foreground.
    pub code: u32,
    pub background: u32,
    pub chrome: u32,
    pub panel: u32,
    pub border: u32,
    pub row_border: u32,
    pub text: u32,
    pub muted: u32,
    pub quiet: u32,
    pub blue: u32,
    pub green: u32,
    pub amber: u32,
    /// Work in progress: a project whose agent is running.
    pub orange: u32,
    pub red: u32,
    pub selected: u32,
    pub hover: u32,
    pub primary_text: u32,
    pub blue_tint: u32,
    pub green_tint: u32,
    pub amber_tint: u32,
    pub red_tint: u32,
    pub popover: u32,
    /// Dims the window behind a dialog.
    pub scrim: u32,
    pub popover_hover: u32,
    pub popover_border: u32,
    /// Large areas of state color (usage meters), lighter than the text colors in light mode.
    pub fill_blue: u32,
    pub fill_amber: u32,
    pub fill_red: u32,
    /// Project colors for the rail, cycled per project.
    pub lanes: [u32; 8],
    /// Optional cap on corner radii for crisp flat themes (e.g., `Some(4.0)` for OpenCode).
    pub flat_radius: Option<f32>,
}
impl Global for Palette {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThemeConfig {
    pub mode: AppearanceMode,
    pub dark_preset: ThemePreset,
    pub light_preset: LightThemePreset,
}
impl Global for ThemeConfig {}

impl Palette {
    pub fn dark(preset: ThemePreset) -> Self {
        match preset {
            ThemePreset::DraculaSoft => Self {
                dark: true,
                gradient: None,
                code: 0xf8f8f2,
                background: 0x282a36,
                chrome: 0x31333f,
                panel: 0x343440,
                border: 0x434656,
                row_border: 0x3a3d4a,
                text: 0xf8f8f2,
                muted: 0xa4a9bc,
                quiet: 0x727890,
                blue: 0xbd93f9,
                green: 0x50fa7b,
                amber: 0xf1fa8c,
                orange: 0xffb86c,
                red: 0xff5555,
                selected: 0x3f424b,
                hover: 0x383a47,
                primary_text: 0x1e1f29,
                blue_tint: 0x38314d,
                green_tint: 0x283e35,
                amber_tint: 0x3f3e30,
                red_tint: 0x452b35,
                popover: 0x343644,
                scrim: 0x00000066,
                popover_hover: 0x3f4250,
                popover_border: 0x4b4e60,
                fill_blue: 0xbd93f9,
                fill_amber: 0xffb86c,
                fill_red: 0xff5555,
                lanes: [
                    0xbd93f9, 0x8be9fd, 0x50fa7b, 0xffb86c, 0xff79c6, 0xf1fa8c, 0xff5555,
                    0xa48bf0,
                ],
                flat_radius: None,
            },
            ThemePreset::OpenCode => Self {
                dark: true,
                gradient: None,
                code: 0xf1ece4,
                background: 0x101010,
                chrome: 0x151413,
                panel: 0x1b1a18,
                border: 0x2a2825,
                row_border: 0x22201d,
                text: 0xf1ece4,
                muted: 0x9e988e,
                quiet: 0x6f6a62,
                blue: 0x7fb4ca,
                green: 0x7ec699,
                amber: 0xeab364,
                orange: 0xe89860,
                red: 0xe06c75,
                selected: 0x2b2824,
                hover: 0x23211e,
                primary_text: 0x101010,
                blue_tint: 0x1b272d,
                green_tint: 0x1a2920,
                amber_tint: 0x2c2418,
                red_tint: 0x2e1c1e,
                popover: 0x1c1b19,
                scrim: 0x00000077,
                popover_hover: 0x282623,
                popover_border: 0x33302c,
                fill_blue: 0x7fb4ca,
                fill_amber: 0xeab364,
                fill_red: 0xe06c75,
                lanes: [
                    0x7fb4ca, 0xeab364, 0x7ec699, 0xe89860, 0xd19a66, 0xc5a3ff, 0xe06c75,
                    0x98c379,
                ],
                flat_radius: Some(4.0),
            },
            ThemePreset::Ink => Self {
                dark: true,
                gradient: None,
                code: 0xe6e4dc,
                background: 0x1b201e,
                chrome: 0x212725,
                panel: 0x242b28,
                border: 0x343d39,
                row_border: 0x2b3330,
                text: 0xeceae4,
                muted: 0x9ca6a1,
                quiet: 0x6e7873,
                blue: 0x8db5a3,
                green: 0x82c496,
                amber: 0xd9ba78,
                orange: 0xd99262,
                red: 0xd97575,
                selected: 0x2c3632,
                hover: 0x27302c,
                primary_text: 0x181d1b,
                blue_tint: 0x26352f,
                green_tint: 0x23362a,
                amber_tint: 0x383224,
                red_tint: 0x3b2626,
                popover: 0x252c29,
                scrim: 0x00000073,
                popover_hover: 0x2f3834,
                popover_border: 0x3c4742,
                fill_blue: 0x8db5a3,
                fill_amber: 0xd9ba78,
                fill_red: 0xd97575,
                lanes: [
                    0x8db5a3, 0x9db8c9, 0x82c496, 0xd9ba78, 0xd99262, 0xb8a3c9, 0xd97575,
                    0xa4b58d,
                ],
                flat_radius: None,
            },
            ThemePreset::CatppuccinMocha => Self {
                dark: true,
                gradient: None,
                code: 0xcdd6f4,
                background: 0x1e1e2e,
                chrome: 0x181825,
                panel: 0x262637,
                border: 0x3b3d52,
                row_border: 0x313244,
                text: 0xcdd6f4,
                muted: 0xa6adc8,
                quiet: 0x7f849c,
                blue: 0x89b4fa,
                green: 0xa6e3a1,
                amber: 0xf9e2af,
                orange: 0xfab387,
                red: 0xf38ba8,
                selected: 0x313244,
                hover: 0x2a2b3d,
                primary_text: 0x11111b,
                blue_tint: 0x26314a,
                green_tint: 0x25382e,
                amber_tint: 0x3d382d,
                red_tint: 0x3f2834,
                popover: 0x262637,
                scrim: 0x0000006e,
                popover_hover: 0x313244,
                popover_border: 0x45475a,
                fill_blue: 0x89b4fa,
                fill_amber: 0xf9e2af,
                fill_red: 0xf38ba8,
                lanes: [
                    0x89b4fa, 0xcba6f7, 0xa6e3a1, 0xfab387, 0xf38ba8, 0x94e2d5, 0xf9e2af,
                    0xb4befe,
                ],
                flat_radius: None,
            },
            ThemePreset::TokyoNight => Self {
                dark: true,
                gradient: None,
                code: 0xc0caf5,
                background: 0x1a1b26,
                chrome: 0x16161e,
                panel: 0x24283b,
                border: 0x363b54,
                row_border: 0x292e42,
                text: 0xc0caf5,
                muted: 0x9aa5ce,
                quiet: 0x687094,
                blue: 0x7aa2f7,
                green: 0x9ece6a,
                amber: 0xe0af68,
                orange: 0xff9e64,
                red: 0xf7768e,
                selected: 0x283457,
                hover: 0x24283b,
                primary_text: 0x15161e,
                blue_tint: 0x222c47,
                green_tint: 0x253328,
                amber_tint: 0x383024,
                red_tint: 0x3b232e,
                popover: 0x222536,
                scrim: 0x00000070,
                popover_hover: 0x2c3147,
                popover_border: 0x3b4261,
                fill_blue: 0x7aa2f7,
                fill_amber: 0xe0af68,
                fill_red: 0xf7768e,
                lanes: [
                    0x7aa2f7, 0xbb9af7, 0x9ece6a, 0xe0af68, 0xf7768e, 0x7dcfff, 0xff9e64,
                    0x73daca,
                ],
                flat_radius: None,
            },
            ThemePreset::GruvboxDark => Self {
                dark: true,
                gradient: None,
                code: 0xebdbb2,
                background: 0x282828,
                chrome: 0x1d2021,
                panel: 0x32302f,
                border: 0x504945,
                row_border: 0x3c3836,
                text: 0xebdbb2,
                muted: 0xbdae93,
                quiet: 0x928374,
                blue: 0x83a598,
                green: 0xb8bb26,
                amber: 0xfabd2f,
                orange: 0xfe8019,
                red: 0xfb4934,
                selected: 0x3c3836,
                hover: 0x353230,
                primary_text: 0x1d2021,
                blue_tint: 0x2e3936,
                green_tint: 0x363925,
                amber_tint: 0x423823,
                red_tint: 0x452825,
                popover: 0x32302f,
                scrim: 0x0000006b,
                popover_hover: 0x3c3836,
                popover_border: 0x504945,
                fill_blue: 0x83a598,
                fill_amber: 0xfabd2f,
                fill_red: 0xfb4934,
                lanes: [
                    0x83a598, 0xd3869b, 0xb8bb26, 0xfabd2f, 0xfe8019, 0x8ec07c, 0xfb4934,
                    0xd79921,
                ],
                flat_radius: None,
            },
            ThemePreset::RosePine => Self {
                dark: true,
                gradient: None,
                code: 0xe0def4,
                background: 0x191724,
                chrome: 0x1f1d2e,
                panel: 0x26233a,
                border: 0x403d52,
                row_border: 0x2d2a42,
                text: 0xe0def4,
                muted: 0x908caa,
                quiet: 0x6e6a86,
                blue: 0x9ccfd8,
                green: 0x31748f,
                amber: 0xf6c177,
                orange: 0xebbcba,
                red: 0xeb6f92,
                selected: 0x2d2945,
                hover: 0x26233a,
                primary_text: 0x191724,
                blue_tint: 0x24313b,
                green_tint: 0x1e2c36,
                amber_tint: 0x39302a,
                red_tint: 0x3b2333,
                popover: 0x26233a,
                scrim: 0x00000073,
                popover_hover: 0x312d4a,
                popover_border: 0x403d52,
                fill_blue: 0x9ccfd8,
                fill_amber: 0xf6c177,
                fill_red: 0xeb6f92,
                lanes: [
                    0x9ccfd8, 0xc4a7e7, 0x31748f, 0xf6c177, 0xebbcba, 0xeb6f92, 0xa8d5ba,
                    0x908caa,
                ],
                flat_radius: None,
            },
            ThemePreset::FlexokiDark => Self {
                dark: true,
                gradient: None,
                code: 0xcecdc3,
                background: 0x100f0f,
                chrome: 0x1c1b1a,
                panel: 0x22211f,
                border: 0x343331,
                row_border: 0x282726,
                text: 0xcecdc3,
                muted: 0x878580,
                quiet: 0x575653,
                blue: 0x4385be,
                green: 0x879a39,
                amber: 0xd0a215,
                orange: 0xda702c,
                red: 0xd14d41,
                selected: 0x282726,
                hover: 0x22211f,
                primary_text: 0xfffcf0,
                blue_tint: 0x1a2835,
                green_tint: 0x242918,
                amber_tint: 0x302815,
                red_tint: 0x331d1b,
                popover: 0x1c1b1a,
                scrim: 0x0000007a,
                popover_hover: 0x282726,
                popover_border: 0x403e3c,
                fill_blue: 0x4385be,
                fill_amber: 0xd0a215,
                fill_red: 0xd14d41,
                lanes: [
                    0x4385be, 0x8b7ec8, 0x879a39, 0xd0a215, 0xda702c, 0x3aa99f, 0xd14d41,
                    0xce5d97,
                ],
                flat_radius: None,
            },
            ThemePreset::OneDark => Self {
                dark: true,
                gradient: None,
                code: 0xabb2bf,
                background: 0x24272d,
                chrome: 0x2b2e35,
                panel: 0x2f333a,
                border: 0x3a3e47,
                row_border: 0x31353c,
                text: 0xdcdfe4,
                muted: 0x959ba6,
                quiet: 0x6c727d,
                blue: 0x74ade8,
                green: 0x98c379,
                amber: 0xe5c07b,
                orange: 0xf0883e,
                red: 0xe06c75,
                selected: 0x2f3d52,
                hover: 0x33373f,
                primary_text: 0x1e2127,
                blue_tint: 0x2a3647,
                green_tint: 0x2c3a2e,
                amber_tint: 0x3b3427,
                red_tint: 0x3e2b2f,
                popover: 0x2e3138,
                scrim: 0x0000005c,
                popover_hover: 0x3b3f48,
                popover_border: 0x434852,
                fill_blue: 0x74ade8,
                fill_amber: 0xe5c07b,
                fill_red: 0xe06c75,
                lanes: [
                    0x74ade8, 0xc678dd, 0x98c379, 0xe5c07b, 0xe06c75, 0x56b6c2, 0xd19a66,
                    0xa0a8f0,
                ],
                flat_radius: None,
            },
            ThemePreset::Midnight => Self {
                dark: true,
                gradient: None,
                code: 0xd9e2f2,
                background: 0x1c1c1c,
                chrome: 0x151515,
                panel: 0x252525,
                border: 0x383838,
                row_border: 0x303030,
                text: 0xe5e5e5,
                muted: 0xa1a1a1,
                quiet: 0x737373,
                blue: 0x8ab4f8,
                green: 0x86efac,
                amber: 0xfacc15,
                orange: 0xfbbf24,
                red: 0xf87171,
                selected: 0x2d2d2d,
                hover: 0x292929,
                primary_text: 0x171717,
                blue_tint: 0x243044,
                green_tint: 0x203527,
                amber_tint: 0x3a3219,
                red_tint: 0x3b2424,
                popover: 0x252525,
                scrim: 0x00000073,
                popover_hover: 0x303030,
                popover_border: 0x454545,
                fill_blue: 0x8ab4f8,
                fill_amber: 0xfacc15,
                fill_red: 0xf87171,
                lanes: [
                    0x8ab4f8, 0xc4b5fd, 0x86efac, 0xfbbf24, 0xf9a8d4, 0x67e8f9, 0xfca5a5,
                    0xa5b4fc,
                ],
                flat_radius: None,
            },
            ThemePreset::Nord => Self {
                dark: true,
                gradient: None,
                code: 0xd8dee9,
                background: 0x2e3440,
                chrome: 0x242933,
                panel: 0x3b4252,
                border: 0x4c566a,
                row_border: 0x434c5e,
                text: 0xeceff4,
                muted: 0xa5b1c2,
                quiet: 0x7b88a1,
                blue: 0x88c0d0,
                green: 0xa3be8c,
                amber: 0xebcb8b,
                orange: 0xd08770,
                red: 0xbf616a,
                selected: 0x434c5e,
                hover: 0x373e4d,
                primary_text: 0x2e3440,
                blue_tint: 0x2c3c47,
                green_tint: 0x2f3c33,
                amber_tint: 0x423c2f,
                red_tint: 0x432f34,
                popover: 0x3b4252,
                scrim: 0x00000066,
                popover_hover: 0x434c5e,
                popover_border: 0x4c566a,
                fill_blue: 0x88c0d0,
                fill_amber: 0xebcb8b,
                fill_red: 0xbf616a,
                lanes: [
                    0x88c0d0, 0x81a1c1, 0xa3be8c, 0xebcb8b, 0xd08770, 0xb48ead, 0xbf616a,
                    0x8fbcbb,
                ],
                flat_radius: None,
            },
            ThemePreset::Kanagawa => Self {
                dark: true,
                gradient: None,
                code: 0xdcd7ba,
                background: 0x1f1f28,
                chrome: 0x16161d,
                panel: 0x2a2a37,
                border: 0x3e3e52,
                row_border: 0x2d2d3a,
                text: 0xdcd7ba,
                muted: 0x9e9b89,
                quiet: 0x727169,
                blue: 0x7e9cd8,
                green: 0x98bb6c,
                amber: 0xdca561,
                orange: 0xffa066,
                red: 0xe46876,
                selected: 0x2d4f67,
                hover: 0x2a2a37,
                primary_text: 0x16161d,
                blue_tint: 0x243045,
                green_tint: 0x283628,
                amber_tint: 0x3b3224,
                red_tint: 0x3d242a,
                popover: 0x2a2a37,
                scrim: 0x00000073,
                popover_hover: 0x363646,
                popover_border: 0x46465c,
                fill_blue: 0x7e9cd8,
                fill_amber: 0xdca561,
                fill_red: 0xe46876,
                lanes: [
                    0x7e9cd8, 0x957fb8, 0x98bb6c, 0xdca561, 0xffa066, 0x7aa89f, 0xe46876,
                    0x7fb4ca,
                ],
                flat_radius: None,
            },
            ThemePreset::Aurora => Self {
                dark: true,
                gradient: Some(BgGradient {
                    angle: 145.,
                    from: 0x0c1724,
                    to: 0x142c2e,
                }),
                code: 0xd7efe9,
                background: 0x102129,
                chrome: 0x0a141c,
                panel: 0x152a33,
                border: 0x24424c,
                row_border: 0x1c353e,
                text: 0xe2f5f0,
                muted: 0x8fb3ad,
                quiet: 0x5c807b,
                blue: 0x5eead4,
                green: 0x6ee7b7,
                amber: 0xfcd34d,
                orange: 0xfdba74,
                red: 0xfca5a5,
                selected: 0x1b3c44,
                hover: 0x173139,
                primary_text: 0x0a141c,
                blue_tint: 0x17363c,
                green_tint: 0x183830,
                amber_tint: 0x363320,
                red_tint: 0x3a2429,
                popover: 0x152a33,
                scrim: 0x00000073,
                popover_hover: 0x1e3944,
                popover_border: 0x2b4e59,
                fill_blue: 0x5eead4,
                fill_amber: 0xfcd34d,
                fill_red: 0xfca5a5,
                lanes: [
                    0x5eead4, 0x7dd3fc, 0x6ee7b7, 0xfcd34d, 0xa7f3d0, 0x38bdf8, 0xfca5a5,
                    0x99f6e4,
                ],
                flat_radius: None,
            },
            ThemePreset::Dusk => Self {
                dark: true,
                gradient: Some(BgGradient {
                    angle: 155.,
                    from: 0x16132b,
                    to: 0x281833,
                }),
                code: 0xe9e4f5,
                background: 0x1e152f,
                chrome: 0x130f22,
                panel: 0x261d3a,
                border: 0x3d3057,
                row_border: 0x2f2445,
                text: 0xf0ebf8,
                muted: 0xa698c2,
                quiet: 0x746591,
                blue: 0xc4b5fd,
                green: 0x86efac,
                amber: 0xfde047,
                orange: 0xfdba74,
                red: 0xf472b6,
                selected: 0x34264f,
                hover: 0x2c2044,
                primary_text: 0x130f22,
                blue_tint: 0x2d244a,
                green_tint: 0x203532,
                amber_tint: 0x3a3222,
                red_tint: 0x3f2238,
                popover: 0x271e3b,
                scrim: 0x00000073,
                popover_hover: 0x34284e,
                popover_border: 0x473866,
                fill_blue: 0xc4b5fd,
                fill_amber: 0xfde047,
                fill_red: 0xf472b6,
                lanes: [
                    0xc4b5fd, 0xf472b6, 0x93c5fd, 0xfdba74, 0x86efac, 0xe879f9, 0xfde047,
                    0xa5b4fc,
                ],
                flat_radius: None,
            },
            ThemePreset::Cosmos => Self {
                dark: true,
                gradient: Some(BgGradient {
                    angle: 165.,
                    from: 0x0a0d17,
                    to: 0x161f38,
                }),
                code: 0xdce7f9,
                background: 0x101627,
                chrome: 0x090c14,
                panel: 0x161e34,
                border: 0x283556,
                row_border: 0x1e2842,
                text: 0xe6eefc,
                muted: 0x90a3c7,
                quiet: 0x5d7094,
                blue: 0x93c5fd,
                green: 0x6ee7b7,
                amber: 0xfde68a,
                orange: 0xfdba74,
                red: 0xfca5a5,
                selected: 0x222f4f,
                hover: 0x1b2640,
                primary_text: 0x090c14,
                blue_tint: 0x1c2c4d,
                green_tint: 0x183333,
                amber_tint: 0x363222,
                red_tint: 0x3a232b,
                popover: 0x161e34,
                scrim: 0x0000007a,
                popover_hover: 0x202c4a,
                popover_border: 0x304068,
                fill_blue: 0x93c5fd,
                fill_amber: 0xfde68a,
                fill_red: 0xfca5a5,
                lanes: [
                    0x93c5fd, 0xfde68a, 0xc4b5fd, 0x6ee7b7, 0x7dd3fc, 0xf9a8d4, 0xfdba74,
                    0xa5b4fc,
                ],
                flat_radius: None,
            },
            ThemePreset::Ember => Self {
                dark: true,
                gradient: Some(BgGradient {
                    angle: 150.,
                    from: 0x191313,
                    to: 0x291916,
                }),
                code: 0xf2e4dc,
                background: 0x211614,
                chrome: 0x140f0f,
                panel: 0x2b1e1b,
                border: 0x45312c,
                row_border: 0x352521,
                text: 0xf5eae4,
                muted: 0xb59c94,
                quiet: 0x826c65,
                blue: 0xfb923c,
                green: 0xa3e635,
                amber: 0xfbbf24,
                orange: 0xf97316,
                red: 0xf87171,
                selected: 0x3d2924,
                hover: 0x33221e,
                primary_text: 0x140f0f,
                blue_tint: 0x3b271d,
                green_tint: 0x2c341d,
                amber_tint: 0x3d311c,
                red_tint: 0x402222,
                popover: 0x2b1e1b,
                scrim: 0x00000073,
                popover_hover: 0x392723,
                popover_border: 0x523933,
                fill_blue: 0xfb923c,
                fill_amber: 0xfbbf24,
                fill_red: 0xf87171,
                lanes: [
                    0xfb923c, 0xfbbf24, 0xf87171, 0xfdba74, 0xa3e635, 0xfca5a5, 0xe879f9,
                    0xfde047,
                ],
                flat_radius: None,
            },
        }
    }

    pub fn light(preset: LightThemePreset) -> Self {
        match preset {
            LightThemePreset::CrispLight => Self {
                dark: false,
                gradient: None,
                code: 0x383a42,
                background: 0xfcfcfc,
                chrome: 0xf3f3f4,
                panel: 0xf6f6f7,
                border: 0xe0e0e3,
                row_border: 0xededef,
                text: 0x2c2d31,
                muted: 0x76787f,
                quiet: 0xa2a4aa,
                blue: 0x2f6fde,
                green: 0x3b7d3e,
                amber: 0xa86a00,
                orange: 0xd9620f,
                red: 0xc2414b,
                selected: 0xe2e8f1,
                hover: 0xebebed,
                primary_text: 0xffffff,
                blue_tint: 0xe7effc,
                green_tint: 0xe8f3e9,
                amber_tint: 0xfbf3e3,
                red_tint: 0xfbe9ea,
                popover: 0xf5f5f6,
                scrim: 0x0000001f,
                popover_hover: 0xe5e5e8,
                popover_border: 0xd8d8dc,
                fill_blue: 0x7fa9ef,
                fill_amber: 0xf0c36a,
                fill_red: 0xec8a91,
                lanes: [
                    0x2f6fde, 0x8a3fc7, 0x3b8a3e, 0xb07800, 0xc2414b, 0x1f8a99, 0xc0601a,
                    0x5b62c9,
                ],
                flat_radius: None,
            },
            LightThemePreset::Paper => Self {
                dark: false,
                gradient: None,
                code: 0x2b302d,
                background: 0xf0eee8,
                chrome: 0xe6e3dc,
                panel: 0xebe8e1,
                border: 0xd4d0c7,
                row_border: 0xe0ddd4,
                text: 0x1e2422,
                muted: 0x646b67,
                quiet: 0x919793,
                blue: 0x295248,
                green: 0x386b4a,
                amber: 0x946b24,
                orange: 0xb55e2d,
                red: 0xad3e3e,
                selected: 0xdcd9d0,
                hover: 0xe3e0d8,
                primary_text: 0xf5f3ee,
                blue_tint: 0xdce6e2,
                green_tint: 0xdfe9e1,
                amber_tint: 0xf0e8d5,
                red_tint: 0xf0dfdf,
                popover: 0xece9e2,
                scrim: 0x00000024,
                popover_hover: 0xe0ddd4,
                popover_border: 0xcbc7bd,
                fill_blue: 0x5c8a7c,
                fill_amber: 0xd6b16b,
                fill_red: 0xd98080,
                lanes: [
                    0x295248, 0x45697a, 0x386b4a, 0x946b24, 0xb55e2d, 0x6b567a, 0xad3e3e,
                    0x5c6e3b,
                ],
                flat_radius: None,
            },
            LightThemePreset::CatppuccinLatte => Self {
                dark: false,
                gradient: None,
                code: 0x4c4f69,
                background: 0xeff1f5,
                chrome: 0xe6e9ef,
                panel: 0xe9ecf2,
                border: 0xccd0da,
                row_border: 0xdce0e8,
                text: 0x4c4f69,
                muted: 0x6c6f85,
                quiet: 0x8c8fa1,
                blue: 0x1e66f5,
                green: 0x40a02b,
                amber: 0xdf8e1d,
                orange: 0xfe640b,
                red: 0xd20f39,
                selected: 0xdce2f0,
                hover: 0xe2e6ee,
                primary_text: 0xffffff,
                blue_tint: 0xdde7fb,
                green_tint: 0xdfefe0,
                amber_tint: 0xf8eedb,
                red_tint: 0xf8dfe5,
                popover: 0xeceff4,
                scrim: 0x00000021,
                popover_hover: 0xdce0e8,
                popover_border: 0xbcc0cc,
                fill_blue: 0x729ff7,
                fill_amber: 0xebb96c,
                fill_red: 0xe6728b,
                lanes: [
                    0x1e66f5, 0x8839ef, 0x40a02b, 0xdf8e1d, 0xd20f39, 0x179299, 0xfe640b,
                    0x7287fd,
                ],
                flat_radius: None,
            },
            LightThemePreset::GruvboxLight => Self {
                dark: false,
                gradient: None,
                code: 0x3c3836,
                background: 0xfbf1c7,
                chrome: 0xf2e5bc,
                panel: 0xf5eac2,
                border: 0xd5c4a1,
                row_border: 0xebdbb2,
                text: 0x3c3836,
                muted: 0x665c54,
                quiet: 0x928374,
                blue: 0x076678,
                green: 0x79740e,
                amber: 0xb57614,
                orange: 0xaf3a03,
                red: 0x9d0006,
                selected: 0xebdbb2,
                hover: 0xf0e2b8,
                primary_text: 0xfbf1c7,
                blue_tint: 0xdee8d6,
                green_tint: 0xece8c1,
                amber_tint: 0xf5e3b5,
                red_tint: 0xf3d4be,
                popover: 0xf4e8be,
                scrim: 0x00000026,
                popover_hover: 0xebdbb2,
                popover_border: 0xc9b896,
                fill_blue: 0x458588,
                fill_amber: 0xd79921,
                fill_red: 0xcc241d,
                lanes: [
                    0x076678, 0x8f3f71, 0x79740e, 0xb57614, 0xaf3a03, 0x427b58, 0x9d0006,
                    0x458588,
                ],
                flat_radius: None,
            },
            LightThemePreset::TokyoNightDay => Self {
                dark: false,
                gradient: None,
                code: 0x3760bf,
                background: 0xe6e7ed,
                chrome: 0xd8d9e0,
                panel: 0xdfe0e7,
                border: 0xc4c6d0,
                row_border: 0xd2d4dc,
                text: 0x343b58,
                muted: 0x6172b0,
                quiet: 0x848cb5,
                blue: 0x2e7de9,
                green: 0x587539,
                amber: 0x8c6c3e,
                orange: 0xb15c00,
                red: 0xd20065,
                selected: 0xcfd6e8,
                hover: 0xdadce5,
                primary_text: 0xffffff,
                blue_tint: 0xd4e1f5,
                green_tint: 0xdbe3d7,
                amber_tint: 0xe8e0d4,
                red_tint: 0xf0d5e1,
                popover: 0xe2e3ea,
                scrim: 0x00000024,
                popover_hover: 0xd4d6e0,
                popover_border: 0xb8bbc8,
                fill_blue: 0x6b9ef0,
                fill_amber: 0xb89662,
                fill_red: 0xe36298,
                lanes: [
                    0x2e7de9, 0x7847bd, 0x587539, 0x8c6c3e, 0xd20065, 0x007197, 0xb15c00,
                    0x387068,
                ],
                flat_radius: None,
            },
            LightThemePreset::RosePineDawn => Self {
                dark: false,
                gradient: None,
                code: 0x575279,
                background: 0xfaf4ed,
                chrome: 0xf2e9e1,
                panel: 0xf6efe8,
                border: 0xdfdad9,
                row_border: 0xede4dc,
                text: 0x575279,
                muted: 0x797593,
                quiet: 0x9893a5,
                blue: 0x286983,
                green: 0x56949f,
                amber: 0xea9d34,
                orange: 0xd7827e,
                red: 0xb4637a,
                selected: 0xece3dd,
                hover: 0xf1e8e0,
                primary_text: 0xfaf4ed,
                blue_tint: 0xe3ecee,
                green_tint: 0xe5eff0,
                amber_tint: 0xf8ecd9,
                red_tint: 0xf4e3e8,
                popover: 0xf4ece4,
                scrim: 0x00000020,
                popover_hover: 0xebe1d8,
                popover_border: 0xd6cfc9,
                fill_blue: 0x56949f,
                fill_amber: 0xefb768,
                fill_red: 0xd0899d,
                lanes: [
                    0x286983, 0x907aa9, 0x56949f, 0xea9d34, 0xd7827e, 0xb4637a, 0x6b8e78,
                    0x797593,
                ],
                flat_radius: None,
            },
            LightThemePreset::FlexokiLight => Self {
                dark: false,
                gradient: None,
                code: 0x100f0f,
                background: 0xfffcf0,
                chrome: 0xf2f0e5,
                panel: 0xf7f5eb,
                border: 0xdad8ce,
                row_border: 0xe6e4d9,
                text: 0x100f0f,
                muted: 0x6f6e69,
                quiet: 0x9f9d96,
                blue: 0x205ea6,
                green: 0x66800b,
                amber: 0xad8301,
                orange: 0xbc5215,
                red: 0xaf3029,
                selected: 0xe8e5d8,
                hover: 0xf0eee2,
                primary_text: 0xfffcf0,
                blue_tint: 0xe4edf5,
                green_tint: 0xecf0dc,
                amber_tint: 0xf7efd6,
                red_tint: 0xf6e4e2,
                popover: 0xf8f6ec,
                scrim: 0x00000020,
                popover_hover: 0xebe8dc,
                popover_border: 0xcecdc3,
                fill_blue: 0x4385be,
                fill_amber: 0xd0a215,
                fill_red: 0xd14d41,
                lanes: [
                    0x205ea6, 0x5e409d, 0x66800b, 0xad8301, 0xbc5215, 0x24837b, 0xaf3029,
                    0xa02f6f,
                ],
                flat_radius: None,
            },
            LightThemePreset::OneLight => Self {
                dark: false,
                gradient: None,
                code: 0x383a42,
                background: 0xfafafa,
                chrome: 0xeaeaeb,
                panel: 0xf0f0f1,
                border: 0xd8d8dc,
                row_border: 0xe5e5e8,
                text: 0x383a42,
                muted: 0x696c77,
                quiet: 0xa0a1a7,
                blue: 0x4078f2,
                green: 0x50a14f,
                amber: 0xc18401,
                orange: 0xd19a66,
                red: 0xe45649,
                selected: 0xdbe5f8,
                hover: 0xe6e6e8,
                primary_text: 0xffffff,
                blue_tint: 0xe5eeff,
                green_tint: 0xe6f4e6,
                amber_tint: 0xfaf0dc,
                red_tint: 0xfce7e5,
                popover: 0xf3f3f4,
                scrim: 0x0000001f,
                popover_hover: 0xe4e4e7,
                popover_border: 0xd2d2d6,
                fill_blue: 0x7aa2f7,
                fill_amber: 0xe2b14a,
                fill_red: 0xee857c,
                lanes: [
                    0x4078f2, 0xa626a4, 0x50a14f, 0xc18401, 0xe45649, 0x0184bc, 0x986801,
                    0x5c6bc0,
                ],
                flat_radius: None,
            },
            LightThemePreset::NordLight => Self {
                dark: false,
                gradient: None,
                code: 0x2e3440,
                background: 0xeceff4,
                chrome: 0xe0e5ee,
                panel: 0xe5e9f0,
                border: 0xcbd2df,
                row_border: 0xd8dee9,
                text: 0x2e3440,
                muted: 0x5c6678,
                quiet: 0x8691a6,
                blue: 0x5e81ac,
                green: 0x4c7a56,
                amber: 0xa67428,
                orange: 0xb85d3b,
                red: 0xbf616a,
                selected: 0xd8e0ec,
                hover: 0xe2e6ee,
                primary_text: 0xffffff,
                blue_tint: 0xdde6f2,
                green_tint: 0xddeae0,
                amber_tint: 0xf4ebd9,
                red_tint: 0xf3dfe1,
                popover: 0xe7ebf2,
                scrim: 0x00000021,
                popover_hover: 0xd8dee9,
                popover_border: 0xc2cad8,
                fill_blue: 0x81a1c1,
                fill_amber: 0xd4a45a,
                fill_red: 0xd07a82,
                lanes: [
                    0x5e81ac, 0x88a1c4, 0x4c7a56, 0xa67428, 0xb85d3b, 0x8f6b94, 0xbf616a,
                    0x4f8a8b,
                ],
                flat_radius: None,
            },
            LightThemePreset::MorningMist => Self {
                dark: false,
                gradient: Some(BgGradient {
                    angle: 155.,
                    from: 0xf5f9fe,
                    to: 0xe5eef9,
                }),
                code: 0x1e293b,
                background: 0xeef4fb,
                chrome: 0xe2eaf5,
                panel: 0xe8f0fa,
                border: 0xc9d7ea,
                row_border: 0xd8e3f2,
                text: 0x1e293b,
                muted: 0x586982,
                quiet: 0x8496af,
                blue: 0x2563eb,
                green: 0x15803d,
                amber: 0xb45309,
                orange: 0xc2410c,
                red: 0xdc2626,
                selected: 0xd7e4f7,
                hover: 0xe2ecf9,
                primary_text: 0xffffff,
                blue_tint: 0xdbeafe,
                green_tint: 0xdcfce7,
                amber_tint: 0xfef3c7,
                red_tint: 0xfee2e2,
                popover: 0xeff5fc,
                scrim: 0x00000020,
                popover_hover: 0xdce7f5,
                popover_border: 0xc0d0e6,
                fill_blue: 0x60a5fa,
                fill_amber: 0xf59e0b,
                fill_red: 0xf87171,
                lanes: [
                    0x2563eb, 0x7c3aed, 0x0d9488, 0xd97706, 0xe11d48, 0x0284c7, 0x4f46e5,
                    0x15803d,
                ],
                flat_radius: None,
            },
            LightThemePreset::Apricot => Self {
                dark: false,
                gradient: Some(BgGradient {
                    angle: 145.,
                    from: 0xfef9f4,
                    to: 0xf8eae0,
                }),
                code: 0x3b2820,
                background: 0xfbf2ea,
                chrome: 0xf3e5da,
                panel: 0xf7ece3,
                border: 0xe2ccbc,
                row_border: 0xecd9cb,
                text: 0x36241c,
                muted: 0x785c4f,
                quiet: 0xa38577,
                blue: 0xc2410c,
                green: 0x3f7a43,
                amber: 0xb45309,
                orange: 0xea580c,
                red: 0xbe123c,
                selected: 0xefdcd0,
                hover: 0xf5e5d9,
                primary_text: 0xffffff,
                blue_tint: 0xfde8dc,
                green_tint: 0xe4efe2,
                amber_tint: 0xfcefd4,
                red_tint: 0xfbe2e7,
                popover: 0xfaf0e8,
                scrim: 0x00000020,
                popover_hover: 0xefe0d4,
                popover_border: 0xdac2b0,
                fill_blue: 0xea7a47,
                fill_amber: 0xe69c35,
                fill_red: 0xe15c77,
                lanes: [
                    0xc2410c, 0xd97706, 0x3f7a43, 0xbe123c, 0x9333ea, 0x0f766e, 0xea580c,
                    0x2563eb,
                ],
                flat_radius: None,
            },
            LightThemePreset::Matcha => Self {
                dark: false,
                gradient: Some(BgGradient {
                    angle: 150.,
                    from: 0xf7faf5,
                    to: 0xe6f2e4,
                }),
                code: 0x203024,
                background: 0xeff6ec,
                chrome: 0xe2ede0,
                panel: 0xe8f2e5,
                border: 0xc5dac2,
                row_border: 0xd5e5d2,
                text: 0x1e2e22,
                muted: 0x556b59,
                quiet: 0x829986,
                blue: 0x2f7d4c,
                green: 0x2f7d4c,
                amber: 0xa16207,
                orange: 0xc2410c,
                red: 0xb91c1c,
                selected: 0xd6e8d3,
                hover: 0xe2efe0,
                primary_text: 0xffffff,
                blue_tint: 0xdaf0df,
                green_tint: 0xdaf0df,
                amber_tint: 0xf8efd4,
                red_tint: 0xf9e2e2,
                popover: 0xf1f7ef,
                scrim: 0x00000020,
                popover_hover: 0xdbe9d8,
                popover_border: 0xbcd3b9,
                fill_blue: 0x59a674,
                fill_amber: 0xd99b26,
                fill_red: 0xdf6464,
                lanes: [
                    0x2f7d4c, 0x0d9488, 0x65a30d, 0xa16207, 0x2563eb, 0xc2410c, 0x7c3aed,
                    0x059669,
                ],
                flat_radius: None,
            },
        }
    }

    fn new(dark: bool, dark_preset: ThemePreset, light_preset: LightThemePreset) -> Self {
        if dark {
            Self::dark(dark_preset)
        } else {
            Self::light(light_preset)
        }
    }
    pub fn lane(&self, i: usize) -> u32 {
        self.lanes[i % self.lanes.len()]
    }

    pub const fn corner(self, normal: f32) -> f32 {
        match self.flat_radius {
            Some(cap) if normal > cap => cap,
            _ => normal,
        }
    }

    pub const fn is_opencode(self) -> bool {
        self.flat_radius.is_some()
    }

    /// Whether surfaces paint translucent glass over the macOS window blur.
    /// Light themes stay opaque, because glass reads muddy behind light chrome.
    pub fn glass(&self) -> bool {
        self.dark && glass_enabled()
    }

    /// The window's base fill: theme chrome, translucent when glass is on.
    pub fn window_bg(&self) -> Hsla {
        let chrome: Hsla = rgb(self.chrome).into();
        if self.glass() { chrome.opacity(GLASS_WINDOW_ALPHA) } else { chrome }
    }

    /// Fill for chrome that sits directly on the window: title bar, rail,
    /// sidebars, side panel and status bar. With glass on they are clear, so
    /// the window glass shows through as one continuous sheet.
    pub fn shell_bg(&self) -> Hsla {
        if self.glass() { transparent_black() } else { rgb(self.chrome).into() }
    }

    /// The main pane's fill: `surface_bg`, laid thinly over the window glass.
    pub fn pane_bg(&self) -> Background {
        if !self.glass() {
            return self.surface_bg();
        }
        let tint = |c: u32| Hsla::from(rgb(c)).opacity(GLASS_PANE_ALPHA);
        match self.gradient {
            Some(g) => linear_gradient(
                g.angle,
                linear_color_stop(tint(g.from), 0.),
                linear_color_stop(tint(g.to), 1.),
            ),
            None => tint(self.background).into(),
        }
    }

    /// The backdrop blur marker for frosted surfaces, when glass is on: a quad
    /// with this border colour (and no border width) blurs what is drawn
    /// beneath it. Chat: backdrop blur, adapted from Monocode (MIT).
    pub fn frost(&self, window: &Window) -> Option<Hsla> {
        self.glass()
            .then(|| backdrop_blur_marker(FROST_SIGMA * window.scale_factor()))
    }

    /// Fill for popovers and menus: translucent over frosted glass when glass is on.
    pub fn popover_bg(&self) -> Hsla {
        let popover: Hsla = rgb(self.popover).into();
        if self.glass() { popover.opacity(GLASS_POPOVER_ALPHA) } else { popover }
    }

    /// Fills `surface` with `fill`. With glass on, the fill tints a blur of what
    /// is drawn behind the surface instead, like CSS `backdrop-filter`. The
    /// glass is a first child, so call this before adding children; `radius`
    /// must match the surface's corners. With glass off this is `.bg(fill)`.
    pub fn frosted<E: Styled + ParentElement>(&self, surface: E, fill: Hsla, radius: Pixels) -> E {
        if !self.glass() {
            return surface.bg(fill);
        }
        let colors = *self;
        surface.child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    if let Some(marker) = colors.frost(window) {
                        window.paint_quad(quad(
                            bounds,
                            radius,
                            fill,
                            px(0.),
                            marker,
                            BorderStyle::default(),
                        ));
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
    }

    /// Fill for raised cards on the main pane, such as the composer.
    pub fn card_bg(&self) -> Hsla {
        let panel: Hsla = rgb(self.panel).into();
        if self.glass() { panel.opacity(GLASS_CARD_ALPHA) } else { panel }
    }

    /// Background brush for main surfaces: a linear gradient when the theme
    /// defines one, otherwise the solid `background` color.
    pub fn surface_bg(&self) -> Background {
        match self.gradient {
            Some(g) => linear_gradient(
                g.angle,
                linear_color_stop(rgb(g.from), 0.),
                linear_color_stop(rgb(g.to), 1.),
            ),
            None => rgb(self.background).into(),
        }
    }
}

pub fn palette(cx: &App) -> Palette {
    *cx.global::<Palette>()
}
pub fn ui_font() -> SharedString {
    if is_monospace_ui() {
        mono()
    } else {
        TYPOGRAPHY.with_borrow(|t| t.0.clone())
    }
}
pub fn mono() -> SharedString {
    TYPOGRAPHY.with_borrow(|t| t.1.clone())
}
pub fn ui_size() -> f32 {
    TYPOGRAPHY.with_borrow(|t| t.2)
}
pub fn mono_size() -> f32 {
    TYPOGRAPHY.with_borrow(|t| t.3)
}
/// Scale a deliberately smaller or larger interface label with the selected base size.
pub fn scaled_ui(size: f32) -> f32 {
    size * ui_size() / UI_SIZE
}
/// Scale code and chip labels with the selected monospace base size.
pub fn scaled_mono(size: f32) -> f32 {
    size * mono_size() / MONO_SIZE
}

/// Switch fonts and their base sizes; `None` means the default. Every window redraws with them.
pub fn set_fonts(ui: Option<&str>, mono: Option<&str>, ui_size: Option<f32>, mono_size: Option<f32>, cx: &mut App) {
    let (def_ui, def_mono) = default_fonts(cx);
    let (ui, mono) = (SharedString::from(ui.unwrap_or(def_ui).to_string()), SharedString::from(mono.unwrap_or(def_mono).to_string()));
    TYPOGRAPHY.with_borrow_mut(|t| *t = (ui, mono, ui_size.unwrap_or(UI_SIZE), mono_size.unwrap_or(MONO_SIZE)));
    let t = Theme::global_mut(cx);
    t.font_family = ui_font();
    t.mono_font_family = self::mono();
    // Component chrome is based on a 15px rem while workspace copy is 13px.
    t.font_size = px(self::ui_size() + 2.);
    t.mono_font_size = px(self::mono_size());
    cx.refresh_windows();
}

/// Toggle monospace-first interface typography and redraw every window.
pub fn set_monospace_ui(enabled: bool, cx: &mut App) {
    MONOSPACE_UI.set(enabled);
    Theme::global_mut(cx).font_family = ui_font();
    cx.refresh_windows();
}

/// Whether monospace-first UI mode is currently active.
pub fn is_monospace_ui() -> bool {
    MONOSPACE_UI.get()
}

/// Whether the Glass setting is on and the platform can blur behind the window.
pub fn glass_enabled() -> bool {
    cfg!(target_os = "macos") && GLASS.get()
}

/// Record the Glass setting without redrawing. `set_theme` applies it.
pub fn set_glass_pref(enabled: bool) {
    GLASS.set(enabled);
}

/// Turn Glass on or off and redraw every window with it.
pub fn set_glass(enabled: bool, window: &Window, cx: &mut App) {
    GLASS.set(enabled);
    apply(window.appearance(), cx);
    sync_backdrop(window, cx);
    cx.refresh_windows();
}

/// Ask macOS to blur the desktop behind the window when glass is on.
/// Otherwise the window stays opaque, so nothing behind it needs drawing.
fn sync_backdrop(window: &Window, cx: &App) {
    window.set_background_appearance(if palette(cx).glass() {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Opaque
    });
}

/// Read the actual window appearance on startup and whenever macOS changes it.
pub fn sync(window: &mut Window, cx: &mut App) {
    apply(window.appearance(), cx);
    sync_backdrop(window, cx);
    window.refresh();
}

pub fn init(cx: &mut App) {
    let (def_ui, def_mono) = default_fonts(cx);
    TYPOGRAPHY.with_borrow_mut(|t| *t = (def_ui.into(), def_mono.into(), UI_SIZE, MONO_SIZE));
    cx.set_global(ThemeConfig::default());
    apply(cx.window_appearance(), cx);
}

/// Update the active appearance mode and light/dark presets and redraw every window.
pub fn set_theme(
    mode: AppearanceMode,
    dark_preset: ThemePreset,
    light_preset: LightThemePreset,
    window: &Window,
    cx: &mut App,
) {
    cx.set_global(ThemeConfig {
        mode,
        dark_preset,
        light_preset,
    });
    apply(window.appearance(), cx);
    sync_backdrop(window, cx);
    cx.refresh_windows();
}

fn resolve_appearance(system: WindowAppearance, mode: AppearanceMode) -> WindowAppearance {
    // `CHAT_THEME=dark` or `light` pins the appearance, for checking the other one.
    match std::env::var("CHAT_THEME").as_deref() {
        Ok("dark") => WindowAppearance::Dark,
        Ok("light") => WindowAppearance::Light,
        _ => match mode {
            AppearanceMode::System => system,
            AppearanceMode::Light => WindowAppearance::Light,
            AppearanceMode::Dark => WindowAppearance::Dark,
        },
    }
}

fn apply(system_appearance: WindowAppearance, cx: &mut App) {
    let config = *cx.global::<ThemeConfig>();
    let appearance = resolve_appearance(system_appearance, config.mode);
    Theme::change(appearance, None, cx);
    let p = Palette::new(
        ThemeMode::from(appearance).is_dark(),
        config.dark_preset,
        config.light_preset,
    );
    cx.set_global(p);
    let c = |v: u32| -> Hsla { rgb(v).into() };
    let t = Theme::global_mut(cx);
    // GPUI Component sizes controls in rem, and Root sets rem to this value.
    t.font_size = px(ui_size() + 2.);
    t.font_family = ui_font();
    t.mono_font_family = mono();
    t.mono_font_size = px(mono_size());
    if let Some(flat) = p.flat_radius {
        t.radius = px(flat);
        t.radius_lg = px(flat);
    } else {
        t.radius = px(8.);
        t.radius_lg = px(12.);
    }
    t.shadow = false;
    // GPUI Component's Root paints this under the whole window. With glass on
    // it must be clear, or it hides the blur. Chat paints its own surfaces.
    t.background = if p.glass() { transparent_black() } else { c(p.background) };
    t.foreground = c(p.text);
    t.border = c(p.border);
    t.input = c(p.border);
    t.muted = c(p.chrome);
    t.muted_foreground = c(p.muted);
    t.primary = c(p.blue);
    t.primary_foreground = c(p.primary_text);
    t.primary_hover = c(p.blue).opacity(0.9);
    t.primary_active = c(p.blue).opacity(0.8);
    t.secondary = c(p.panel);
    t.secondary_foreground = c(p.text);
    t.secondary_hover = c(p.hover);
    t.secondary_active = c(p.border);
    t.accent = c(p.hover);
    t.accent_foreground = c(p.text);
    t.selection = c(p.selected);
    t.caret = c(p.blue);
    t.popover = c(p.popover);
    t.popover_foreground = c(p.text);
    t.ring = c(p.blue);
    t.link = c(p.blue);
    t.title_bar = p.shell_bg();
    t.title_bar_border = c(p.border);
    t.list_active = c(p.selected);
    t.list_active_border = c(p.selected);
    t.list_hover = c(p.hover);
    t.scrollbar = c(p.background).opacity(0.);
    t.scrollbar_thumb = c(p.quiet).opacity(if p.dark { 0.38 } else { 0.34 });
    t.scrollbar_thumb_hover = c(p.muted).opacity(if p.dark { 0.68 } else { 0.62 });
}

#[cfg(test)]
mod tests {
    use super::{
        AppearanceMode, LightThemePreset, MONOSPACE_UI, Palette, ThemeConfig, ThemePreset, apply,
        init, is_monospace_ui, mono, palette, resolve_appearance, set_monospace_ui, ui_font,
    };
    use gpui::{TestAppContext, WindowAppearance, px};
    use gpui_component::Theme;

    #[::core::prelude::v1::test]
    fn dark_presets_have_distinct_shells() {
        let dracula = Palette::dark(ThemePreset::DraculaSoft);
        let ink = Palette::dark(ThemePreset::Ink);
        let mocha = Palette::dark(ThemePreset::CatppuccinMocha);
        let tokyo = Palette::dark(ThemePreset::TokyoNight);
        let gruvbox = Palette::dark(ThemePreset::GruvboxDark);
        let rose = Palette::dark(ThemePreset::RosePine);
        let flexoki = Palette::dark(ThemePreset::FlexokiDark);
        let one_dark = Palette::dark(ThemePreset::OneDark);
        let midnight = Palette::dark(ThemePreset::Midnight);

        assert_eq!(dracula.background, 0x282a36);
        assert_eq!(ink.background, 0x1b201e);
        assert_eq!(mocha.background, 0x1e1e2e);
        assert_eq!(tokyo.background, 0x1a1b26);
        assert_eq!(gruvbox.background, 0x282828);
        assert_eq!(rose.background, 0x191724);
        assert_eq!(flexoki.background, 0x100f0f);
        assert_eq!(one_dark.background, 0x24272d);
        assert_eq!(midnight.background, 0x1c1c1c);
        assert_ne!(dracula.blue, one_dark.blue);

        assert!(Palette::dark(ThemePreset::Nord).gradient.is_none());
        assert!(Palette::dark(ThemePreset::Kanagawa).gradient.is_none());
        for preset in [
            ThemePreset::Aurora,
            ThemePreset::Dusk,
            ThemePreset::Cosmos,
            ThemePreset::Ember,
        ] {
            let p = Palette::dark(preset);
            assert!(p.dark);
            assert!(p.gradient.is_some());
        }
    }

    #[::core::prelude::v1::test]
    fn light_presets_have_distinct_shells() {
        let crisp = Palette::light(LightThemePreset::CrispLight);
        let paper = Palette::light(LightThemePreset::Paper);
        let latte = Palette::light(LightThemePreset::CatppuccinLatte);
        let gruvbox = Palette::light(LightThemePreset::GruvboxLight);
        let tokyo = Palette::light(LightThemePreset::TokyoNightDay);
        let dawn = Palette::light(LightThemePreset::RosePineDawn);
        let flexoki = Palette::light(LightThemePreset::FlexokiLight);
        let one = Palette::light(LightThemePreset::OneLight);

        assert!(!crisp.dark);
        assert_eq!(crisp.background, 0xfcfcfc);
        assert_eq!(paper.background, 0xf0eee8);
        assert_eq!(latte.background, 0xeff1f5);
        assert_eq!(gruvbox.background, 0xfbf1c7);
        assert_eq!(tokyo.background, 0xe6e7ed);
        assert_eq!(dawn.background, 0xfaf4ed);
        assert_eq!(flexoki.background, 0xfffcf0);
        assert_eq!(one.background, 0xfafafa);
        assert_ne!(crisp.background, paper.background);

        assert!(Palette::light(LightThemePreset::NordLight).gradient.is_none());
        for preset in [
            LightThemePreset::MorningMist,
            LightThemePreset::Apricot,
            LightThemePreset::Matcha,
        ] {
            let p = Palette::light(preset);
            assert!(!p.dark);
            assert!(p.gradient.is_some());
        }
    }

    #[::core::prelude::v1::test]
    fn appearance_mode_overrides_system() {
        assert_eq!(
            resolve_appearance(WindowAppearance::Dark, AppearanceMode::Light),
            WindowAppearance::Light
        );
        assert_eq!(
            resolve_appearance(WindowAppearance::Light, AppearanceMode::Dark),
            WindowAppearance::Dark
        );
        assert_eq!(
            resolve_appearance(WindowAppearance::Dark, AppearanceMode::System),
            WindowAppearance::Dark
        );
    }

    #[::core::prelude::v1::test]
    fn opencode_palette_tokens_and_corner_preserve_existing_defaults() {
        let dracula = Palette::dark(ThemePreset::DraculaSoft);
        assert_eq!(dracula.flat_radius, None);
        assert!(!dracula.is_opencode());
        assert_eq!(dracula.corner(16.), 16.);
        assert_eq!(dracula.corner(4.), 4.);

        for &preset in &ThemePreset::ALL {
            let p = Palette::dark(preset);
            if preset == ThemePreset::OpenCode {
                assert_eq!(p.flat_radius, Some(4.0));
                assert!(p.is_opencode());
            } else {
                assert_eq!(p.flat_radius, None, "{preset:?} should have flat_radius: None");
                assert!(!p.is_opencode());
            }
        }
        for &preset in &LightThemePreset::ALL {
            let p = Palette::light(preset);
            assert_eq!(p.flat_radius, None, "{preset:?} should have flat_radius: None");
            assert!(!p.is_opencode());
        }

        let opencode = Palette::dark(ThemePreset::OpenCode);
        assert!(opencode.dark);
        assert!(opencode.gradient.is_none());
        assert_eq!(opencode.background, 0x101010);
        assert_eq!(opencode.chrome, 0x151413);
        assert_eq!(opencode.panel, 0x1b1a18);
        assert_eq!(opencode.border, 0x2a2825);
        assert_eq!(opencode.row_border, 0x22201d);
        assert_eq!(opencode.text, 0xf1ece4);
        assert_eq!(opencode.code, 0xf1ece4);
        assert_eq!(opencode.muted, 0x9e988e);
        assert_eq!(opencode.quiet, 0x6f6a62);
        assert_eq!(opencode.selected, 0x2b2824);
        assert_eq!(opencode.hover, 0x23211e);
        assert_eq!(opencode.blue, 0x7fb4ca);
        assert_eq!(opencode.green, 0x7ec699);
        assert_eq!(opencode.amber, 0xeab364);
        assert_eq!(opencode.orange, 0xe89860);
        assert_eq!(opencode.red, 0xe06c75);
        assert_eq!(opencode.primary_text, 0x101010);
        assert_eq!(opencode.blue_tint, 0x1b272d);
        assert_eq!(opencode.green_tint, 0x1a2920);
        assert_eq!(opencode.amber_tint, 0x2c2418);
        assert_eq!(opencode.red_tint, 0x2e1c1e);
        assert_eq!(opencode.popover, 0x1c1b19);
        assert_eq!(opencode.scrim, 0x00000077);
        assert_eq!(opencode.popover_hover, 0x282623);
        assert_eq!(opencode.popover_border, 0x33302c);
        assert_eq!(opencode.fill_blue, 0x7fb4ca);
        assert_eq!(opencode.fill_amber, 0xeab364);
        assert_eq!(opencode.fill_red, 0xe06c75);
        assert_eq!(
            opencode.lanes,
            [0x7fb4ca, 0xeab364, 0x7ec699, 0xe89860, 0xd19a66, 0xc5a3ff, 0xe06c75, 0x98c379]
        );
        assert_eq!(opencode.corner(18.), 4.0);
        assert_eq!(opencode.corner(16.), 4.0);
        assert_eq!(opencode.corner(4.), 4.0);
        assert_eq!(opencode.corner(2.), 2.0);
    }

    #[::core::prelude::v1::test]
    fn monospace_ui_toggle_switches_ui_font() {
        let prev = is_monospace_ui();
        MONOSPACE_UI.set(false);
        assert!(!is_monospace_ui());
        let sans = ui_font();
        let code = mono();
        assert_ne!(sans, code);

        MONOSPACE_UI.set(true);
        assert!(is_monospace_ui());
        assert_eq!(ui_font(), code);

        MONOSPACE_UI.set(prev);
    }

    #[gpui::test]
    fn theme_apply_and_set_monospace_ui_update_gpui_theme(cx: &mut TestAppContext) {
        let prev = is_monospace_ui();
        MONOSPACE_UI.set(false);
        cx.update(|cx| {
            gpui_component::init(cx);
            init(cx);

            assert_eq!(palette(cx).flat_radius, None);
            assert_eq!(Theme::global(cx).radius, px(8.));
            assert_eq!(Theme::global(cx).radius_lg, px(12.));
            assert_eq!(Theme::global(cx).font_family, ui_font());

            cx.set_global(ThemeConfig {
                mode: AppearanceMode::Dark,
                dark_preset: ThemePreset::OpenCode,
                light_preset: LightThemePreset::CrispLight,
            });
            apply(WindowAppearance::Dark, cx);
            assert_eq!(palette(cx).flat_radius, Some(4.0));
            assert_eq!(Theme::global(cx).radius, px(4.));
            assert_eq!(Theme::global(cx).radius_lg, px(4.));

            set_monospace_ui(true, cx);
            assert!(is_monospace_ui());
            assert_eq!(Theme::global(cx).font_family, mono());

            set_monospace_ui(false, cx);
            assert!(!is_monospace_ui());
            assert_ne!(Theme::global(cx).font_family, mono());
        });
        MONOSPACE_UI.set(prev);
    }
}

// Chat: backdrop blur, adapted from Monocode (MIT).
#[cfg(test)]
mod frost_tests {
    use super::{FROST_SIGMA, GLASS, LightThemePreset, Palette, ThemePreset};
    use gpui::{Hsla, backdrop_blur_marker, backdrop_blur_sigma, rgb};

    #[::core::prelude::v1::test]
    fn backdrop_marker_round_trips() {
        for sigma in [1., FROST_SIGMA, FROST_SIGMA * 2., 300.] {
            let marker = backdrop_blur_marker(sigma);
            assert_eq!(marker.a, 0., "the marker never paints as a border");
            let decoded = backdrop_blur_sigma(marker).expect("marker decodes");
            assert!((decoded - sigma).abs() < 0.01, "{sigma} decoded as {decoded}");
            // Element opacity only scales alpha, so faded popovers stay frosted.
            assert!(backdrop_blur_sigma(marker.opacity(0.3)).is_some());
        }
        assert_eq!(backdrop_blur_sigma(backdrop_blur_marker(0.)), None);
        assert_eq!(backdrop_blur_sigma(Hsla::default()), None);
        assert_eq!(backdrop_blur_sigma(Hsla::from(rgb(0x343644))), None);
        let mut painted = backdrop_blur_marker(FROST_SIGMA);
        painted.a = 1.;
        assert_eq!(backdrop_blur_sigma(painted), None);
    }

    #[::core::prelude::v1::test]
    fn popover_fill_is_translucent_only_on_dark_glass() {
        let prev = GLASS.get();
        let dark = Palette::dark(ThemePreset::DraculaSoft);
        let light = Palette::light(LightThemePreset::default());
        let opaque: Hsla = rgb(dark.popover).into();

        GLASS.set(false);
        assert_eq!(dark.popover_bg(), opaque);
        assert_eq!(light.popover_bg(), Hsla::from(rgb(light.popover)));

        GLASS.set(true);
        assert_eq!(light.popover_bg(), Hsla::from(rgb(light.popover)), "light stays opaque");
        if cfg!(target_os = "macos") {
            assert!((dark.popover_bg().a - 0.72).abs() < 1e-6);
            assert_eq!(dark.card_bg().a, 0.62, "card glass alpha unchanged");
        }
        GLASS.set(prev);
    }
}
