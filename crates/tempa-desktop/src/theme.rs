//! Tempa's look: true black (or near-white) surfaces, colour reserved for
//! status and the primary action. The component library's default theme supplies every token; this
//! module overrides the few surfaces that set the app's character and adds a
//! small palette for status colours the library does not name.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::{App, Hsla, Image, ImageFormat, Rgba, Window, px, rgb, rgba};

fn hsla(color: Rgba) -> Hsla {
    color.into()
}

/// A named colour scheme the user can pick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThemePreset {
    /// True black or near-white surfaces with a blue primary action.
    #[default]
    Tempa,
    /// Titanium surfaces, copper-ember accent; the default of older versions.
    TempaForge,
    TempaNeutral,
    OneDark,
    TokyoNight,
    CatppuccinMocha,
    GruvboxDark,
    SolarizedLight,
}

impl ThemePreset {
    pub fn all() -> &'static [ThemePreset] {
        &[
            Self::Tempa,
            Self::TempaForge,
            Self::TempaNeutral,
            Self::OneDark,
            Self::TokyoNight,
            Self::CatppuccinMocha,
            Self::GruvboxDark,
            Self::SolarizedLight,
        ]
    }

    /// Stable identifier for settings files.
    pub fn id(self) -> &'static str {
        match self {
            Self::Tempa => "tempa",
            // Not "tempa-forge": settings that still name the old default move
            // to the new one (see `AppSettings::adopt_redesign`).
            Self::TempaForge => "forge",
            Self::TempaNeutral => "tempa-neutral",
            Self::OneDark => "one-dark",
            Self::TokyoNight => "tokyo-night",
            Self::CatppuccinMocha => "catppuccin-mocha",
            Self::GruvboxDark => "gruvbox-dark",
            Self::SolarizedLight => "solarized-light",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tempa => "Tempa",
            Self::TempaForge => "Tempa Forge",
            Self::TempaNeutral => "Tempa Neutral",
            Self::OneDark => "One Dark",
            Self::TokyoNight => "Tokyo Night",
            Self::CatppuccinMocha => "Catppuccin Mocha",
            Self::GruvboxDark => "Gruvbox Dark",
            Self::SolarizedLight => "Solarized Light",
        }
    }

    /// Unknown ids fall back to the default preset.
    pub fn from_id(id: &str) -> Self {
        if id == "zed-one-dark" {
            return Self::OneDark;
        }
        Self::all()
            .iter()
            .copied()
            .find(|preset| preset.id() == id)
            .unwrap_or_default()
    }

    /// Whether the preset has a light and a dark scheme.
    pub fn has_both_modes(self) -> bool {
        matches!(self, Self::Tempa | Self::TempaNeutral)
    }

    pub fn default_mode(self) -> ThemeMode {
        match self {
            Self::TempaNeutral | Self::SolarizedLight => ThemeMode::Light,
            _ => ThemeMode::Dark,
        }
    }

    /// Three representative colours `(background, surface, accent)` for theme pickers.
    pub fn preview_swatches(self) -> (Hsla, Hsla, Hsla) {
        let s = scheme(self, self.default_mode().is_dark());
        (
            hsla(rgb(s.background)),
            hsla(rgb(s.muted)),
            hsla(rgb(s.accent)),
        )
    }

    fn index(self) -> u8 {
        Self::all().iter().position(|p| *p == self).unwrap_or(0) as u8
    }
}

/// The preset the last `apply_preset` installed; `palette` reads it.
static ACTIVE_PRESET: AtomicU8 = AtomicU8::new(0);

/// The preset currently applied to the app.
pub fn active_preset() -> ThemePreset {
    ThemePreset::all()
        .get(ACTIVE_PRESET.load(Ordering::Relaxed) as usize)
        .copied()
        .unwrap_or_default()
}

/// Interface and monospace font sizes (px) that `apply_preset` keeps.
static FONT_SIZE: AtomicU16 = AtomicU16::new(16);
static MONO_FONT_SIZE: AtomicU16 = AtomicU16::new(13);

/// Clamps UI and mono font sizes to the supported ranges (11..=20, 10..=18).
fn clamp_typography(font_size: u16, mono_font_size: u16) -> (u16, u16) {
    (font_size.clamp(11, 20), mono_font_size.clamp(10, 18))
}

/// Sets the interface and monospace font sizes live. Out-of-range values are
/// clamped. Later `apply_preset` calls keep these sizes.
pub fn apply_typography(font_size: u16, mono_font_size: u16, cx: &mut App) {
    let (font_size, mono_font_size) = clamp_typography(font_size, mono_font_size);
    FONT_SIZE.store(font_size, Ordering::Relaxed);
    MONO_FONT_SIZE.store(mono_font_size, Ordering::Relaxed);
    Theme::update(cx, |theme| {
        theme.font_size = px(font_size as f32);
        theme.mono_font_size = px(mono_font_size as f32);
    });
}

/// Parses `#RRGGBB` or `RRGGBB` (case-insensitive). Empty or invalid is `None`.
pub fn parse_hex_color(input: &str) -> Option<Rgba> {
    let text = input.trim();
    let hex = text.strip_prefix('#').unwrap_or(text);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok().map(rgb)
}

/// Slots of [`CUSTOM`]: background, sidebar, surface, accent, foreground.
const CUSTOM_BACKGROUND: usize = 0;
const CUSTOM_SIDEBAR: usize = 1;
const CUSTOM_SURFACE: usize = 2;
const CUSTOM_ACCENT: usize = 3;
const CUSTOM_FOREGROUND: usize = 4;

type CustomOverrides = [Option<Rgba>; 5];

/// Additions blue and deletions orange instead of green and red.
static BLUE_ORANGE: AtomicBool = AtomicBool::new(false);

/// Tailwind blue and orange, 600 on light and 400 on dark, as `(added, removed)`.
fn blue_orange(dark: bool) -> (u32, u32) {
    if dark {
        (0x51a2ff, 0xff8904)
    } else {
        (0x155dfc, 0xf54900)
    }
}

/// Switches the colours of additions and deletions, in diffs and change counts.
pub fn apply_diff_colors(colors: tempa_engine::DiffColors, cx: &mut App) {
    BLUE_ORANGE.store(
        colors == tempa_engine::DiffColors::BlueOrange,
        Ordering::Relaxed,
    );
    // `change` restores the theme's own green and red before they are replaced or kept.
    let mode = if cx.theme().is_dark() {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    apply_preset(active_preset(), mode, None, cx);
}

/// The user's colour overrides; `apply_preset` and `palette` read them.
static CUSTOM: Mutex<CustomOverrides> = Mutex::new([None; 5]);

fn custom_overrides() -> CustomOverrides {
    *CUSTOM.lock().unwrap_or_else(|e| e.into_inner())
}

/// Installs the user's hex overrides over the active preset. Blank or invalid
/// fields keep the preset's colour. `background`, `sidebar`, `accent` (the
/// theme's `primary`) and `foreground` are written to the theme; `surface`
/// and `accent` also reach [`palette`].
pub fn apply_custom_colors(colors: &tempa_engine::CustomThemeColors, cx: &mut App) {
    let parse = |text: &str| parse_hex_color(text);
    *CUSTOM.lock().unwrap_or_else(|e| e.into_inner()) = [
        parse(&colors.background),
        parse(&colors.sidebar),
        parse(&colors.surface),
        parse(&colors.accent),
        parse(&colors.foreground),
    ];
    // Rebuild from the preset so a cleared field drops its old override.
    let preset = active_preset();
    Theme::update(cx, |theme| {
        let scheme = scheme(preset, theme.is_dark());
        write_colors(theme, scheme);
    });
}

/// The Tempa logo, decoded once.
pub fn logo_image() -> Arc<Image> {
    static LOGO: OnceLock<Arc<Image>> = OnceLock::new();
    LOGO.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../assets/logo.png").to_vec(),
        ))
    })
    .clone()
}

/// Every colour of one scheme. Solid colours are `0xRRGGBB`; the four
/// translucent overlays are `0xRRGGBBAA`.
struct Scheme {
    dark: bool,
    background: u32,
    foreground: u32,
    sidebar: u32,
    sidebar_foreground: u32,
    title_bar: u32,
    border: u32,
    input: u32,
    muted: u32,
    muted_foreground: u32,
    popover: u32,
    secondary: u32,
    secondary_hover: u32,
    list_hover: u32,
    list_active: u32,
    primary: u32,
    primary_hover: u32,
    primary_foreground: u32,
    text_secondary: u32,
    text_faint: u32,
    added: u32,
    removed: u32,
    warning: u32,
    file: u32,
    terminal: u32,
    /// Quiet inline blocks (`Palette::inset`).
    inset: u32,
    /// Highlights: active badges, selected cards, onboarding steps.
    accent: u32,
}

// The surface, text and status values of the two default schemes follow T3
// Code's MIT-licensed web theme; see THIRD_PARTY_NOTICES.md.
const TEMPA_DARK: Scheme = Scheme {
    dark: true,
    background: 0x000000,
    foreground: 0xf5f5f5,
    sidebar: 0x000000,
    sidebar_foreground: 0xf1f3f7,
    title_bar: 0x000000,
    border: 0xffffff14,
    input: 0xffffff1c,
    muted: 0x0a0a0a,
    muted_foreground: 0xa3a3a3,
    popover: 0x111111,
    secondary: 0x1e1e1e,
    secondary_hover: 0x262626,
    list_hover: 0xffffff14,
    list_active: 0xffffff1c,
    primary: 0x346bf1,
    primary_hover: 0x2f60d9,
    primary_foreground: 0xffffff,
    text_secondary: 0xc9c9c9,
    text_faint: 0x8f8f8f,
    added: 0x00d492,
    removed: 0xff6467,
    warning: 0xffba00,
    file: 0x51a2ff,
    terminal: 0x000000,
    inset: 0x0a0a0a,
    accent: 0x346bf1,
};

const TEMPA_LIGHT: Scheme = Scheme {
    dark: false,
    background: 0xfcfcfc,
    foreground: 0x27272a,
    sidebar: 0xfafafa,
    sidebar_foreground: 0x18181b,
    title_bar: 0xfcfcfc,
    border: 0xe4e4e7,
    input: 0xd4d4d8,
    muted: 0xf4f4f5,
    muted_foreground: 0x71717b,
    popover: 0xffffff,
    secondary: 0xebebed,
    secondary_hover: 0xe4e4e7,
    list_hover: 0x18181b0a,
    list_active: 0x18181b12,
    primary: 0x1b4ed8,
    primary_hover: 0x3160dc,
    primary_foreground: 0xffffff,
    text_secondary: 0x52525c,
    text_faint: 0x71717b,
    added: 0x007a55,
    removed: 0xc10007,
    warning: 0xbb4d00,
    file: 0x1447e6,
    terminal: 0xfcfcfc,
    inset: 0xf4f4f5,
    accent: 0x1b4ed8,
};

const TEMPA_FORGE: Scheme = Scheme {
    dark: true,
    background: 0x121418,
    foreground: 0xf3f5f8,
    sidebar: 0x0d0f12,
    sidebar_foreground: 0xa8b2c1,
    title_bar: 0x0b0d10,
    border: 0xffffff17,
    input: 0xffffff24,
    muted: 0x181b22,
    muted_foreground: 0x8791a3,
    popover: 0x181b22,
    secondary: 0x1d212a,
    secondary_hover: 0x252a35,
    list_hover: 0xffffff0e,
    list_active: 0xffffff18,
    primary: 0xf0883e,
    primary_hover: 0xf59a58,
    primary_foreground: 0x111317,
    text_secondary: 0xa8b2c1,
    text_faint: 0x6e7889,
    added: 0x22c55e,
    removed: 0xf87171,
    warning: 0xfbbf24,
    file: 0x7cc4e8,
    terminal: 0x0b0d10,
    inset: 0x14171d,
    accent: 0xf0883e,
};

const NEUTRAL_DARK: Scheme = Scheme {
    dark: true,
    background: 0x1c1c1c,
    foreground: 0xf3f3f3,
    sidebar: 0x181818,
    sidebar_foreground: 0xd6d6d6,
    title_bar: 0x141414,
    border: 0xffffff14,
    input: 0xffffff24,
    muted: 0x262626,
    muted_foreground: 0x8a8a8a,
    popover: 0x222222,
    secondary: 0x262626,
    secondary_hover: 0x2e2e2e,
    list_hover: 0xffffff0e,
    list_active: 0xffffff18,
    primary: 0xf3f3f3,
    primary_hover: 0xdedede,
    primary_foreground: 0x141414,
    text_secondary: 0xb5b5b5,
    text_faint: 0x5e5e5e,
    added: 0x70b489,
    removed: 0xfc6b83,
    warning: 0xf1b467,
    file: 0x88c0d0,
    terminal: 0x141414,
    inset: 0x181818,
    accent: 0xf3f3f3,
};

const NEUTRAL_LIGHT: Scheme = Scheme {
    dark: false,
    background: 0xfcfcfc,
    foreground: 0x1b1b1b,
    sidebar: 0xf3f3f3,
    sidebar_foreground: 0x3a3a3a,
    title_bar: 0xf8f8f8,
    border: 0x18181816,
    input: 0x18181824,
    muted: 0xf1f1f1,
    muted_foreground: 0x767676,
    popover: 0xffffff,
    secondary: 0xf1f1f1,
    secondary_hover: 0xe9e9e9,
    list_hover: 0x1818180d,
    list_active: 0x18181816,
    primary: 0x1b1b1b,
    primary_hover: 0x333333,
    primary_foreground: 0xffffff,
    text_secondary: 0x525252,
    text_faint: 0xa3a3a3,
    added: 0x007041,
    removed: 0xbe1744,
    warning: 0xa46701,
    file: 0x166c74,
    terminal: 0xf7f7f7,
    inset: 0xf3f3f3,
    accent: 0x1b1b1b,
};

const ONE_DARK: Scheme = Scheme {
    dark: true,
    background: 0x282c33,
    foreground: 0xdce0e5,
    sidebar: 0x2f343e,
    sidebar_foreground: 0xc8ccd4,
    title_bar: 0x3b414d,
    border: 0x464b57cc,
    input: 0x464b57,
    muted: 0x2f343e,
    muted_foreground: 0xa9afbc,
    popover: 0x2f343e,
    secondary: 0x353b45,
    secondary_hover: 0x3b414d,
    list_hover: 0x363c46,
    list_active: 0x454a56,
    primary: 0x74ade8,
    primary_hover: 0x8cbbec,
    primary_foreground: 0x1c2026,
    text_secondary: 0xa9afbc,
    text_faint: 0x878a98,
    added: 0xa1c181,
    removed: 0xd07277,
    warning: 0xdec184,
    file: 0x6eb4bf,
    terminal: 0x282c33,
    inset: 0x2f343e,
    accent: 0x74ade8,
};

const TOKYO_NIGHT: Scheme = Scheme {
    dark: true,
    background: 0x1a1b26,
    foreground: 0xc0caf5,
    sidebar: 0x16161e,
    sidebar_foreground: 0xa9b1d6,
    title_bar: 0x16161e,
    border: 0x292e42,
    input: 0x3b4261,
    muted: 0x1f2335,
    muted_foreground: 0x737aa2,
    popover: 0x1f2335,
    secondary: 0x24283b,
    secondary_hover: 0x292e42,
    list_hover: 0x292e4299,
    list_active: 0x33467c80,
    primary: 0x7aa2f7,
    primary_hover: 0x89b0ff,
    primary_foreground: 0x16161e,
    text_secondary: 0xa9b1d6,
    text_faint: 0x565f89,
    added: 0x9ece6a,
    removed: 0xf7768e,
    warning: 0xe0af68,
    file: 0x7dcfff,
    terminal: 0x16161e,
    inset: 0x16161e,
    accent: 0x7aa2f7,
};

const CATPPUCCIN_MOCHA: Scheme = Scheme {
    dark: true,
    background: 0x1e1e2e,
    foreground: 0xcdd6f4,
    sidebar: 0x181825,
    sidebar_foreground: 0xbac2de,
    title_bar: 0x11111b,
    border: 0x313244,
    input: 0x45475a,
    muted: 0x181825,
    muted_foreground: 0xa6adc8,
    popover: 0x181825,
    secondary: 0x313244,
    secondary_hover: 0x45475a,
    list_hover: 0x31324499,
    list_active: 0x585b7080,
    primary: 0x89b4fa,
    primary_hover: 0xb4befe,
    primary_foreground: 0x11111b,
    text_secondary: 0xbac2de,
    text_faint: 0x6c7086,
    added: 0xa6e3a1,
    removed: 0xf38ba8,
    warning: 0xf9e2af,
    file: 0x94e2d5,
    terminal: 0x11111b,
    inset: 0x181825,
    accent: 0x89b4fa,
};

const GRUVBOX_DARK: Scheme = Scheme {
    dark: true,
    background: 0x282828,
    foreground: 0xebdbb2,
    sidebar: 0x1d2021,
    sidebar_foreground: 0xd5c4a1,
    title_bar: 0x1d2021,
    border: 0x504945,
    input: 0x665c54,
    muted: 0x32302f,
    muted_foreground: 0xa89984,
    popover: 0x32302f,
    secondary: 0x3c3836,
    secondary_hover: 0x504945,
    list_hover: 0x3c383699,
    list_active: 0x50494580,
    primary: 0x83a598,
    primary_hover: 0x9bb8ac,
    primary_foreground: 0x1d2021,
    text_secondary: 0xbdae93,
    text_faint: 0x7c6f64,
    added: 0xb8bb26,
    removed: 0xfb4934,
    warning: 0xfabd2f,
    file: 0x8ec07c,
    terminal: 0x1d2021,
    inset: 0x1d2021,
    accent: 0x83a598,
};

const SOLARIZED_LIGHT: Scheme = Scheme {
    dark: false,
    background: 0xfdf6e3,
    foreground: 0x586e75,
    sidebar: 0xeee8d5,
    sidebar_foreground: 0x657b83,
    title_bar: 0xe6dfc8,
    border: 0x93a1a14d,
    input: 0x93a1a166,
    muted: 0xeee8d5,
    muted_foreground: 0x839496,
    popover: 0xfdf6e3,
    secondary: 0xeee8d5,
    secondary_hover: 0xe6dfc8,
    list_hover: 0x93a1a122,
    list_active: 0x93a1a133,
    primary: 0x268bd2,
    primary_hover: 0x1f78b4,
    primary_foreground: 0xfdf6e3,
    text_secondary: 0x657b83,
    text_faint: 0x93a1a1,
    added: 0x859900,
    removed: 0xdc322f,
    warning: 0xb58900,
    file: 0x2aa198,
    terminal: 0xeee8d5,
    inset: 0xeee8d5,
    accent: 0x268bd2,
};

/// The scheme for `preset`; see [`ThemePreset::has_both_modes`].
fn scheme(preset: ThemePreset, dark: bool) -> &'static Scheme {
    match preset {
        ThemePreset::Tempa if dark => &TEMPA_DARK,
        ThemePreset::Tempa => &TEMPA_LIGHT,
        ThemePreset::TempaForge => &TEMPA_FORGE,
        ThemePreset::TempaNeutral if dark => &NEUTRAL_DARK,
        ThemePreset::TempaNeutral => &NEUTRAL_LIGHT,
        ThemePreset::OneDark => &ONE_DARK,
        ThemePreset::TokyoNight => &TOKYO_NIGHT,
        ThemePreset::CatppuccinMocha => &CATPPUCCIN_MOCHA,
        ThemePreset::GruvboxDark => &GRUVBOX_DARK,
        ThemePreset::SolarizedLight => &SOLARIZED_LIGHT,
    }
}

/// Switch the whole app to `mode` and apply Tempa's surface overrides.
pub fn apply(mode: ThemeMode, window: Option<&mut Window>, cx: &mut App) {
    apply_preset(ThemePreset::Tempa, mode, window, cx);
}

/// Apply `preset`. Single-mode presets ignore `mode` and use their own.
pub fn apply_preset(
    preset: ThemePreset,
    mode: ThemeMode,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    let scheme = scheme(preset, mode.is_dark());
    let mode = if scheme.dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    ACTIVE_PRESET.store(preset.index(), Ordering::Relaxed);
    Theme::change(mode, window, cx);
    // Colours are edited in a second step: `change` reloads the mode's theme
    // and would overwrite edits made in the same update.
    Theme::update(cx, |theme| write_colors(theme, scheme));
}

/// Writes `s` into `theme`, then lays the user's overrides on top.
fn write_colors(theme: &mut Theme, s: &Scheme) {
    let colors = &mut theme.colors;
    colors.background = solid(s.background);
    colors.foreground = solid(s.foreground);
    colors.sidebar = solid(s.sidebar);
    colors.sidebar_foreground = solid(s.sidebar_foreground);
    colors.sidebar_border = overlay(s.border);
    colors.sidebar_accent = overlay(s.list_active);
    colors.title_bar = solid(s.title_bar);
    colors.title_bar_border = overlay(s.border);
    colors.status_bar = solid(s.title_bar);
    colors.status_bar_border = overlay(s.border);
    colors.border = overlay(s.border);
    colors.input = overlay(s.input);
    colors.muted = solid(s.muted);
    colors.muted_foreground = solid(s.muted_foreground);
    colors.popover = solid(s.popover);
    colors.secondary = solid(s.secondary);
    colors.secondary_hover = solid(s.secondary_hover);
    colors.list_hover = overlay(s.list_hover);
    colors.list_active = overlay(s.list_active);
    colors.list_active_border = Hsla::transparent_black();
    colors.primary = solid(s.primary);
    colors.primary_hover = solid(s.primary_hover);
    colors.primary_foreground = solid(s.primary_foreground);
    if BLUE_ORANGE.load(Ordering::Relaxed) {
        // The diff viewer and editor read these two for added and removed lines.
        let (added, removed) = blue_orange(s.dark);
        colors.success = solid(added);
        colors.danger = solid(removed);
    }
    let custom = custom_overrides();
    if let Some(c) = custom[CUSTOM_BACKGROUND] {
        colors.background = hsla(c);
    }
    if let Some(c) = custom[CUSTOM_SIDEBAR] {
        colors.sidebar = hsla(c);
    }
    if let Some(c) = custom[CUSTOM_ACCENT] {
        colors.primary = hsla(c);
        colors.primary_hover = hsla(c);
    }
    if let Some(c) = custom[CUSTOM_FOREGROUND] {
        colors.foreground = hsla(c);
    }
    theme.font_size = px(FONT_SIZE.load(Ordering::Relaxed) as f32);
    theme.mono_font_size = px(MONO_FONT_SIZE.load(Ordering::Relaxed) as f32);
    theme.radius = px(8.);
    theme.radius_lg = px(12.);
}

fn solid(color: u32) -> Hsla {
    hsla(rgb(color))
}

/// A colour with an alpha byte (`0xRRGGBBAA`); a 24-bit value is fully opaque.
fn overlay(color: u32) -> Hsla {
    if color > 0xffffff {
        hsla(rgba(color))
    } else {
        solid(color)
    }
}

/// Status and surface colours the component theme has no token for.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// Raised cards: prompt bubbles, the composer, the changed-files card.
    pub surface: Hsla,
    /// Quiet inline blocks: handoff lines, expanded traces.
    pub inset: Hsla,
    /// The user's own messages, one step above `surface`.
    pub message: Hsla,
    /// Work in progress.
    pub info: Hsla,
    /// Secondary text, between `foreground` and `muted_foreground`.
    pub text_secondary: Hsla,
    /// The faintest text: placeholders, line numbers.
    pub text_faint: Hsla,
    /// Highlight colour for buttons, active badges and selected cards.
    pub accent: Hsla,
    /// Translucent wash of `accent` for selected-card and badge backgrounds.
    pub accent_surface: Hsla,
    pub added: Hsla,
    pub removed: Hsla,
    pub warning: Hsla,
    pub warning_surface: Hsla,
    pub added_surface: Hsla,
    /// File glyphs.
    pub file: Hsla,
    /// Terminal background.
    pub terminal: Hsla,
}

/// Background, raised-surface and accent swatches of `preset` in its default
/// mode, for theme pickers.
pub fn swatches(preset: ThemePreset) -> [Hsla; 3] {
    let s = scheme(preset, preset.default_mode().is_dark());
    [solid(s.background), solid(s.popover), solid(s.accent)]
}

/// The palette for the active preset in the app's current mode.
pub fn palette(cx: &App) -> Palette {
    let dark = cx.theme().is_dark();
    let mut palette = with_overrides(
        palette_for(active_preset(), dark),
        &custom_overrides(),
        dark,
    );
    if BLUE_ORANGE.load(Ordering::Relaxed) {
        let (added, removed) = blue_orange(dark);
        let alpha = if dark { 0x21 } else { 0x1a };
        palette.added = solid(added);
        palette.added_surface = hsla(rgba((added << 8) | alpha));
        palette.removed = solid(removed);
    }
    palette
}

/// `base` with the user's `surface` and `accent` overrides applied.
fn with_overrides(mut base: Palette, custom: &CustomOverrides, dark: bool) -> Palette {
    if let Some(c) = custom[CUSTOM_SURFACE] {
        base.surface = hsla(c);
    }
    if let Some(c) = custom[CUSTOM_ACCENT] {
        base.accent = hsla(c);
        let alpha = if dark { 0x21 } else { 0x1a };
        base.accent_surface = hsla(Rgba {
            a: alpha as f32 / 255.,
            ..c
        });
    }
    base
}

fn palette_for(preset: ThemePreset, dark: bool) -> Palette {
    let s = scheme(preset, dark);
    let alpha = if s.dark { 0x21 } else { 0x1a };
    Palette {
        surface: solid(s.popover),
        inset: solid(s.inset),
        message: solid(s.secondary),
        // Every scheme's file glyphs already are its informational blue.
        info: solid(s.file),
        text_secondary: solid(s.text_secondary),
        text_faint: solid(s.text_faint),
        accent: solid(s.accent),
        accent_surface: hsla(rgba((s.accent << 8) | alpha)),
        added: solid(s.added),
        removed: solid(s.removed),
        warning: solid(s.warning),
        warning_surface: hsla(rgba((s.warning << 8) | alpha)),
        added_surface: hsla(rgba((s.added << 8) | alpha)),
        file: solid(s.file),
        terminal: solid(s.terminal),
    }
}

/// Shared 4px spacing, radius, and shell geometry tokens so every surface
/// speaks the same visual rhythm.
#[allow(dead_code)]
pub mod layout {
    use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex};
    use gpui_kit::{
        AnyElement, App, Div, IntoElement as _, ParentElement as _, Pixels, SharedString,
        Styled as _, div, prelude::FluentBuilder as _, px,
    };

    // 4px spacing scale
    pub const SPACE_1_PX: f32 = 4.;
    pub const SPACE_2_PX: f32 = 8.;
    pub const SPACE_3_PX: f32 = 12.;
    pub const SPACE_4_PX: f32 = 16.;
    pub const SPACE_5_PX: f32 = 20.;
    pub const SPACE_6_PX: f32 = 24.;
    pub const SPACE_8_PX: f32 = 32.;

    pub fn space_1() -> Pixels {
        px(SPACE_1_PX)
    }
    pub fn space_2() -> Pixels {
        px(SPACE_2_PX)
    }
    pub fn space_3() -> Pixels {
        px(SPACE_3_PX)
    }
    pub fn space_4() -> Pixels {
        px(SPACE_4_PX)
    }
    pub fn space_5() -> Pixels {
        px(SPACE_5_PX)
    }
    pub fn space_6() -> Pixels {
        px(SPACE_6_PX)
    }
    pub fn space_8() -> Pixels {
        px(SPACE_8_PX)
    }

    // Radii
    pub fn radius_sm() -> Pixels {
        px(6.)
    }
    pub fn radius_md() -> Pixels {
        px(8.)
    }
    pub fn radius_lg() -> Pixels {
        px(10.)
    }
    pub fn radius_pill() -> Pixels {
        px(999.)
    }

    // Standard bar and row heights
    pub const PANEL_HEADER_H_PX: f32 = 44.;
    pub const SUBBAR_H_PX: f32 = 44.;
    pub const DOCK_TAB_H_PX: f32 = 40.;
    /// Header of each workspace column; replaces a window-wide title bar.
    pub const TOPBAR_H_PX: f32 = 52.;
    pub const TERMINAL_BAR_H_PX: f32 = 34.;
    pub const INPUT_H_PX: f32 = 36.;
    pub const ROW_H_COMPACT_PX: f32 = 28.;
    pub const ROW_H_COMFORTABLE_PX: f32 = 34.;
    pub const PALETTE_ROW_H_PX: f32 = 38.;

    pub fn panel_header_h() -> Pixels {
        px(PANEL_HEADER_H_PX)
    }
    pub fn subbar_h() -> Pixels {
        px(SUBBAR_H_PX)
    }
    pub fn dock_tab_h() -> Pixels {
        px(DOCK_TAB_H_PX)
    }
    pub fn terminal_bar_h() -> Pixels {
        px(TERMINAL_BAR_H_PX)
    }
    pub fn input_h() -> Pixels {
        px(INPUT_H_PX)
    }
    pub fn row_h_compact() -> Pixels {
        px(ROW_H_COMPACT_PX)
    }
    pub fn row_h_comfortable() -> Pixels {
        px(ROW_H_COMFORTABLE_PX)
    }
    pub fn palette_row_h() -> Pixels {
        px(PALETTE_ROW_H_PX)
    }

    // Panel and column widths
    pub const SIDEBAR_W_PX: f32 = 256.;
    pub const SIDEBAR_MIN_W_PX: f32 = 208.;
    pub const SIDEBAR_MAX_W_PX: f32 = 480.;
    pub const RIGHT_DOCK_W_PX: f32 = 420.;
    pub const RIGHT_DOCK_MIN_W_PX: f32 = 240.;
    pub const RIGHT_DOCK_MAX_W_PX: f32 = 1200.;
    pub const INSPECTOR_LIST_W_PX: f32 = 280.;
    pub const SETTINGS_RAIL_W_PX: f32 = 216.;
    pub const PAGE_MAX_W_PX: f32 = 760.;

    pub fn sidebar_w() -> Pixels {
        px(SIDEBAR_W_PX)
    }
    pub fn sidebar_min_w() -> Pixels {
        px(SIDEBAR_MIN_W_PX)
    }
    pub fn sidebar_max_w() -> Pixels {
        px(SIDEBAR_MAX_W_PX)
    }
    pub fn right_dock_w() -> Pixels {
        px(RIGHT_DOCK_W_PX)
    }
    pub fn right_dock_min_w() -> Pixels {
        px(RIGHT_DOCK_MIN_W_PX)
    }
    pub fn right_dock_max_w() -> Pixels {
        px(RIGHT_DOCK_MAX_W_PX)
    }
    pub fn inspector_list_w() -> Pixels {
        px(INSPECTOR_LIST_W_PX)
    }
    pub fn settings_rail_w() -> Pixels {
        px(SETTINGS_RAIL_W_PX)
    }
    pub fn page_max_w() -> Pixels {
        px(PAGE_MAX_W_PX)
    }

    // Semantic spacing
    /// Shared between the chat transcript gap and folded-trace negative margin
    /// so `ScrollHandle::top_item` and folded rows never drift.
    pub const TRANSCRIPT_GAP_PX: f32 = 16.;

    pub fn page_pad_x() -> Pixels {
        space_6()
    }
    pub fn page_pad_y() -> Pixels {
        space_5()
    }
    pub fn card_pad_x() -> Pixels {
        space_4()
    }
    pub fn card_pad_y() -> Pixels {
        space_3()
    }

    /// Standard top bar for full-area workspace panels (Board, Memory, Review,
    /// PRs, Devices, Preview).
    pub fn panel_header(cx: &App) -> Div {
        h_flex()
            .flex_none()
            .h(panel_header_h())
            .px(space_4())
            .gap(space_3())
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
    }

    /// Muted section heading with an optional faint count.
    pub fn section_label(
        label: impl Into<SharedString>,
        count: Option<usize>,
        cx: &App,
    ) -> AnyElement {
        let label = label.into();
        h_flex()
            .mt(space_3())
            .h(px(24.))
            .px(space_2())
            .gap(space_1())
            .items_center()
            .child(
                div()
                    .text_xs()
                    .font_medium()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .when_some(count, |this, count| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(super::palette(cx).text_faint)
                        .child(count.to_string()),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_tokens_follow_4px_grid_and_width_bounds() {
        for v in [
            layout::SPACE_1_PX,
            layout::SPACE_2_PX,
            layout::SPACE_3_PX,
            layout::SPACE_4_PX,
            layout::SPACE_5_PX,
            layout::SPACE_6_PX,
            layout::SPACE_8_PX,
            layout::TRANSCRIPT_GAP_PX,
        ] {
            assert_eq!(v % 4.0, 0.0, "spacing {v} must sit on the 4px grid");
        }
        assert!(layout::sidebar_min_w() < layout::sidebar_w());
        assert!(layout::sidebar_w() < layout::sidebar_max_w());
        assert!(layout::right_dock_min_w() < layout::right_dock_w());
        assert!(layout::right_dock_w() < layout::right_dock_max_w());
    }

    #[test]
    fn preset_ids_round_trip() {
        for preset in ThemePreset::all() {
            assert_eq!(ThemePreset::from_id(preset.id()), *preset);
            assert_eq!(ThemePreset::all()[preset.index() as usize], *preset);
            assert!(!preset.label().is_empty());
        }
        assert_eq!(ThemePreset::from_id("nope"), ThemePreset::Tempa);
        assert_eq!(ThemePreset::from_id("tempa-forge"), ThemePreset::Tempa);
        assert_eq!(
            ThemePreset::from_id("tempa-neutral"),
            ThemePreset::TempaNeutral
        );
    }

    #[test]
    fn default_mode_matches_scheme() {
        for preset in ThemePreset::all() {
            let dark = preset.default_mode().is_dark();
            assert_eq!(scheme(*preset, dark).dark, dark, "{}", preset.id());
        }
    }

    #[test]
    fn typography_is_clamped() {
        assert_eq!(clamp_typography(0, 99), (11, 18));
        assert_eq!(clamp_typography(99, 0), (20, 10));
        assert_eq!(clamp_typography(14, 12), (14, 12));
    }

    #[test]
    fn default_preset_is_true_black_or_light() {
        assert_eq!(ThemePreset::all()[0], ThemePreset::default());
        assert_eq!(
            tempa_engine::AppSettings::default().theme_preset,
            ThemePreset::default().id()
        );
        assert!(ThemePreset::Tempa.default_mode().is_dark());
        assert_eq!(scheme(ThemePreset::Tempa, true).background, 0);
        for preset in ThemePreset::all() {
            let both = scheme(*preset, true).dark != scheme(*preset, false).dark;
            assert_eq!(preset.has_both_modes(), both, "{}", preset.id());
        }
    }

    #[test]
    fn forge_keeps_its_copper_accent() {
        let forge = palette_for(ThemePreset::TempaForge, true);
        assert_eq!(forge.accent, solid(0xf0883e));
        assert_eq!(forge.inset, solid(0x14171d));
        assert_eq!(forge.surface, solid(0x181b22));
    }

    #[test]
    fn every_preset_has_a_visible_accent() {
        for preset in ThemePreset::all() {
            let p = palette_for(*preset, preset.default_mode().is_dark());
            assert_ne!(p.accent, p.surface, "{}", preset.id());
            assert!(p.accent_surface.a > 0.0 && p.accent_surface.a < 0.5);
        }
    }

    #[test]
    fn hex_colors_parse_with_or_without_hash() {
        assert_eq!(parse_hex_color("#F0883E"), Some(rgb(0xf0883e)));
        assert_eq!(parse_hex_color("f0883e"), Some(rgb(0xf0883e)));
        assert_eq!(parse_hex_color("  #0d0F12 "), Some(rgb(0x0d0f12)));
        assert_eq!(parse_hex_color("#000000"), Some(rgb(0)));
    }

    #[test]
    fn invalid_hex_colors_are_rejected() {
        for bad in [
            "", "#", "#fff", "#12345", "#1234567", "#gggggg", "+12345", "##123456",
        ] {
            assert_eq!(parse_hex_color(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn overrides_replace_only_surface_and_accent() {
        let base = palette_for(ThemePreset::TempaForge, true);
        let mut custom: CustomOverrides = [None; 5];
        assert_eq!(with_overrides(base, &custom, true).accent, base.accent);
        custom[CUSTOM_SURFACE] = parse_hex_color("#112233");
        custom[CUSTOM_ACCENT] = parse_hex_color("#445566");
        let p = with_overrides(base, &custom, true);
        assert_eq!(p.surface, solid(0x112233));
        assert_eq!(p.accent, solid(0x445566));
        assert_ne!(p.accent_surface, base.accent_surface);
        assert_eq!(p.inset, base.inset);
    }

    #[test]
    fn palette_follows_preset() {
        let a = palette_for(ThemePreset::TokyoNight, true);
        let b = palette_for(ThemePreset::SolarizedLight, false);
        assert_ne!(a.added, b.added);
        assert_ne!(a.terminal, b.terminal);
    }
}
