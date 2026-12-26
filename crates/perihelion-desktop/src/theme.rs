//! Perihelion's look: true black (or near-white) surfaces, colour reserved for
//! status and the primary action. The component library's default theme supplies every token; this
//! module overrides the few surfaces that set the app's character and adds a
//! small palette for status colours the library does not name.

use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::component::highlighter::HighlightTheme;
use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::{
    App, Global, Hsla, Image, ImageFormat, Pixels, Rgba, SharedString, Window, WindowAppearance,
    px, rgb, rgba,
};
use perihelion_engine::{
    AppSettings, CustomTheme, Engine, ThemeColors, ThemeSyntax, default_theme_colors,
};

/// How settings name a theme of the user's own: `custom:<id>`.
pub const CUSTOM_PREFIX: &str = "custom:";

fn hsla(color: Rgba) -> Hsla {
    color.into()
}

/// A named colour scheme the user can pick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThemePreset {
    /// True black or near-white surfaces with a blue primary action.
    #[default]
    Perihelion,
    /// Titanium surfaces, copper-ember accent; the default of older versions.
    PerihelionForge,
    PerihelionNeutral,
    OneDark,
    TokyoNight,
    CatppuccinMocha,
    GruvboxDark,
    SolarizedLight,
    // T3 Code's built-in palettes. Its first one carries its brand, so it has
    // its own name here.
    Orchid,
    Grove,
    Ocean,
    Ember,
    Iris,
}

impl ThemePreset {
    pub fn all() -> &'static [ThemePreset] {
        &[
            Self::Perihelion,
            Self::PerihelionForge,
            Self::PerihelionNeutral,
            Self::OneDark,
            Self::TokyoNight,
            Self::CatppuccinMocha,
            Self::GruvboxDark,
            Self::SolarizedLight,
            Self::Orchid,
            Self::Grove,
            Self::Ocean,
            Self::Ember,
            Self::Iris,
        ]
    }

    /// Stable identifier for settings files.
    pub fn id(self) -> &'static str {
        match self {
            Self::Perihelion => "perihelion",
            // Not "tempa-forge": settings that still name the old default move
            // to the new one (see `AppSettings::adopt_redesign`).
            Self::PerihelionForge => "forge",
            Self::PerihelionNeutral => "perihelion-neutral",
            Self::OneDark => "one-dark",
            Self::TokyoNight => "tokyo-night",
            Self::CatppuccinMocha => "catppuccin-mocha",
            Self::GruvboxDark => "gruvbox-dark",
            Self::SolarizedLight => "solarized-light",
            Self::Orchid => "orchid",
            Self::Grove => "grove",
            Self::Ocean => "ocean",
            Self::Ember => "ember",
            Self::Iris => "iris",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Perihelion => "Perihelion",
            Self::PerihelionForge => "Perihelion Forge",
            Self::PerihelionNeutral => "Perihelion Neutral",
            Self::OneDark => "One Dark",
            Self::TokyoNight => "Tokyo Night",
            Self::CatppuccinMocha => "Catppuccin Mocha",
            Self::GruvboxDark => "Gruvbox Dark",
            Self::SolarizedLight => "Solarized Light",
            Self::Orchid => "Orchid",
            Self::Grove => "Grove",
            Self::Ocean => "Ocean",
            Self::Ember => "Ember",
            Self::Iris => "Iris",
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
        matches!(self, Self::Perihelion | Self::PerihelionNeutral) || self.roles(false).is_some()
    }

    /// The colour roles of a preset that comes from T3 Code.
    fn roles(self, dark: bool) -> Option<&'static [(&'static str, &'static str)]> {
        use perihelion_engine as t;
        let (light, night) = match self {
            Self::Orchid => (t::ORCHID_LIGHT, t::ORCHID_DARK),
            Self::Grove => (t::GROVE_LIGHT, t::GROVE_DARK),
            Self::Ocean => (t::OCEAN_LIGHT, t::OCEAN_DARK),
            Self::Ember => (t::EMBER_LIGHT, t::EMBER_DARK),
            Self::Iris => (t::IRIS_LIGHT, t::IRIS_DARK),
            _ => return None,
        };
        Some(if dark { night } else { light })
    }

    pub fn default_mode(self) -> ThemeMode {
        match self {
            Self::PerihelionNeutral | Self::SolarizedLight => ThemeMode::Light,
            _ => ThemeMode::Dark,
        }
    }
}

/// What one mode shows.
#[derive(Clone)]
struct Look {
    scheme: Scheme,
    syntax: ThemeSyntax,
}

impl Look {
    fn plain(scheme: Scheme) -> Self {
        Self {
            scheme,
            syntax: ThemeSyntax::default(),
        }
    }
}

/// The light and dark looks in use.
struct Looks {
    chosen: [Look; 2],
    /// They at the "Contrast" setting; `palette` reads them many times in a frame.
    shown: [Look; 2],
    /// The setting, in percent.
    contrast: u16,
}

static LOOKS: Mutex<Option<Looks>> = Mutex::new(None);

fn current_look(dark: bool) -> Look {
    let looks = LOOKS.lock().unwrap_or_else(|e| e.into_inner());
    match &*looks {
        Some(looks) => looks.shown[usize::from(dark)].clone(),
        None => Look::plain(preset_scheme(ThemePreset::Perihelion, dark)),
    }
}

/// Shows these looks at this contrast; what is `None` stays as it was.
fn set_looks(chosen: Option<[Look; 2]>, contrast: Option<u16>) {
    let mut looks = LOOKS.lock().unwrap_or_else(|e| e.into_inner());
    let (before, at) = match looks.take() {
        Some(looks) => (Some(looks.chosen), looks.contrast),
        None => (None, 100),
    };
    let contrast = contrast.unwrap_or(at);
    let chosen = chosen.or(before).unwrap_or_else(|| {
        [false, true].map(|dark| Look::plain(preset_scheme(ThemePreset::Perihelion, dark)))
    });
    let shown = chosen.clone().map(|look| Look {
        scheme: contrasted(look.scheme, contrast),
        ..look
    });
    *looks = Some(Looks {
        chosen,
        shown,
        contrast,
    });
}

/// `s` at `contrast` percent, mixed as T3 Code's CSS mixes it: below 100 text and
/// lines fade into what they lie on, above it they move to black or white: away from
/// what they lie on, also where a light theme has a dark sidebar.
fn contrasted(s: Scheme, contrast: u16) -> Scheme {
    let contrast = contrast.clamp(50, 200);
    if contrast == 100 {
        return s;
    }
    let base = f64::from(contrast.min(100)) / 100.;
    let boost = f64::from(contrast.saturating_sub(100)) / 100.;
    let text = |color: u32, surface: u32| {
        let faded = perihelion_engine::mix_oklab(surface, color, base);
        let light =
            perihelion_engine::luminance_of(color) > perihelion_engine::luminance_of(surface);
        let target = if light { 0xffffff } else { 0 };
        perihelion_engine::mix_oklab(faded, target, boost)
    };
    // Lines and row washes: `color-mix(in srgb, ...)` with alpha, then a quarter
    // of the boost towards the text colour.
    let line = |color: u32, text: u32| {
        let (color, alpha) = match color {
            0..=0xff_ffff => (color, 0xff),
            color => (color >> 8, color & 0xff),
        };
        let faded = f64::from(alpha) / 255. * base;
        let toward = boost / 4.;
        let alpha = faded * (1. - toward) + toward;
        let channel = |shift: u32| {
            let of = |color: u32| f64::from((color >> shift) & 0xff);
            let mixed = of(color) * faded * (1. - toward) + of(text) * toward;
            (mixed / alpha).round() as u32
        };
        let mixed = (channel(16) << 16) | (channel(8) << 8) | channel(0);
        encode_wash(mixed, (alpha * 255.).round() as u8)
    };
    Scheme {
        foreground: text(s.foreground, s.background),
        sidebar_foreground: text(s.sidebar_foreground, s.sidebar),
        sidebar_secondary: text(s.sidebar_secondary, s.sidebar),
        sidebar_muted: text(s.sidebar_muted, s.sidebar),
        muted_foreground: text(s.muted_foreground, s.background),
        text_secondary: text(s.text_secondary, s.background),
        text_faint: text(s.text_faint, s.background),
        border: line(s.border, s.foreground),
        input: line(s.input, s.foreground),
        outline: line(s.outline, s.foreground),
        list_hover: line(s.list_hover, s.foreground),
        list_active: line(s.list_active, s.foreground),
        row_hover: line(s.row_hover, s.sidebar_foreground),
        row_active: line(s.row_active, s.sidebar_foreground),
        ..s
    }
}

/// Puts the "Contrast" setting on screen.
pub fn apply_contrast(contrast: u16, window: &mut Window, cx: &mut App) {
    set_looks(None, Some(contrast));
    let mode = cx.theme().mode;
    set_mode(mode, Some(window), cx);
    window.refresh();
}

/// The look of theme `id` in one mode; `None` when the theme has none for it.
fn look(id: &str, custom: &[CustomTheme], dark: bool) -> Option<Look> {
    if let Some(id) = id.strip_prefix(CUSTOM_PREFIX) {
        let theme = custom.iter().find(|theme| theme.id == id)?;
        return Some(Look {
            scheme: scheme_from(theme.colors(dark)?, dark),
            syntax: theme.syntax(dark).clone(),
        });
    }
    let preset = ThemePreset::from_id(id);
    (preset.has_both_modes() || preset.default_mode().is_dark() == dark)
        .then(|| Look::plain(preset_scheme(preset, dark)))
}

/// Which modes theme `id` has, as (light, dark).
pub fn theme_modes(id: &str, custom: &[CustomTheme]) -> (bool, bool) {
    (
        look(id, custom, false).is_some(),
        look(id, custom, true).is_some(),
    )
}

/// The theme the settings show in one mode: the one picked for that mode, else
/// the base theme, else Perihelion when neither has that mode.
pub fn theme_for<'a>(settings: &'a AppSettings, custom: &[CustomTheme], dark: bool) -> &'a str {
    let half = if dark {
        &settings.theme_dark
    } else {
        &settings.theme_light
    };
    half.as_deref()
        .into_iter()
        .chain([settings.theme_preset.as_str()])
        .find(|id| look(id, custom, dark).is_some())
        .unwrap_or(ThemePreset::Perihelion.id())
}

/// Picks theme `id`, for one mode or for every mode it has. A theme with both
/// modes becomes the base theme and clears what was picked per mode.
pub fn pick_theme(
    settings: &mut AppSettings,
    custom: &[CustomTheme],
    id: &str,
    only_dark: Option<bool>,
) {
    let (light, dark) = match only_dark {
        Some(dark) => (!dark, dark),
        None => theme_modes(id, custom),
    };
    if only_dark.is_none() && light && dark {
        settings.theme_preset = id.to_owned();
        settings.theme_light = None;
        settings.theme_dark = None;
        return;
    }
    if light {
        settings.theme_light = Some(id.to_owned());
    }
    if dark {
        settings.theme_dark = Some(id.to_owned());
    }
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
    let size = interface_font_size(cx);
    update_theme(cx, |theme| {
        theme.font_size = size;
        theme.mono_font_size = px(mono_font_size as f32);
    });
}

/// How often [`nudge_font_size`] ran.
#[derive(Default)]
struct Nudges(u16);
impl Global for Nudges {}

/// The chosen size and less than 0.01 px that says how often it was nudged.
// shortcut: 256 sizes, as each keeps its own glyphs in memory. A window that
// draws nothing while exactly 256 nudges pass keeps its old layouts.
fn interface_font_size(cx: &App) -> Pixels {
    let nudges = cx.try_global::<Nudges>().map_or(0, |nudges| nudges.0 % 256);
    px(f32::from(FONT_SIZE.load(Ordering::Relaxed)) + f32::from(nudges) / 32768.)
}

/// Changes the interface font size by less than can be seen, so that every text
/// laid out for the old one is laid out again.
pub(crate) fn nudge_font_size(cx: &mut App) {
    let nudges = cx.default_global::<Nudges>();
    nudges.0 = nudges.0.wrapping_add(1);
    let size = interface_font_size(cx);
    update_theme(cx, |theme| theme.font_size = size);
}

/// The font families the user chose; empty keeps the default.
#[derive(Clone, Default)]
struct Fonts {
    ui: String,
    code: String,
    prompt: String,
    terminal: String,
    /// Sizes of their own, only with "Separate fonts".
    prompt_size: Option<u16>,
    terminal_size: Option<u16>,
}

static FONTS: Mutex<Option<Fonts>> = Mutex::new(None);
static WORD_WRAP: AtomicBool = AtomicBool::new(true);
/// The component library's own families, kept so clearing a choice restores them.
static DEFAULT_FONTS: OnceLock<(SharedString, SharedString)> = OnceLock::new();

fn fonts() -> Fonts {
    FONTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

/// Puts the settings' font families and code wrapping on screen. Without
/// "Separate fonts" the prompt follows the interface and the terminal the code.
pub fn apply_fonts(settings: &AppSettings, cx: &mut App) {
    let separate = |family: &str| {
        if settings.separate_fonts {
            family.to_owned()
        } else {
            String::new()
        }
    };
    *FONTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Fonts {
        ui: settings.ui_font.clone(),
        code: settings.code_font.clone(),
        prompt: separate(&settings.prompt_font),
        terminal: separate(&settings.terminal_font),
        prompt_size: settings
            .separate_fonts
            .then(|| settings.prompt_font_size.clamp(12, 20)),
        terminal_size: settings
            .separate_fonts
            .then(|| settings.terminal_font_size.clamp(8, 20)),
    });
    WORD_WRAP.store(settings.word_wrap, Ordering::Relaxed);
    crate::math::set_enabled(settings.render_math, cx);
    update_theme(cx, write_fonts);
}

/// `Theme::update`, which also puts the component library's code colours back.
fn update_theme(cx: &mut App, change: impl FnOnce(&mut Theme)) {
    Theme::update(cx, change);
    crate::code_colors::install(cx);
}

fn write_fonts(theme: &mut Theme) {
    let (ui, mono) = DEFAULT_FONTS
        .get_or_init(|| (theme.font_family.clone(), theme.mono_font_family.clone()))
        .clone();
    let chosen = fonts();
    let or = |family: String, default: SharedString| {
        if family.is_empty() {
            default
        } else {
            family.into()
        }
    };
    theme.font_family = or(chosen.ui, ui);
    theme.mono_font_family = or(chosen.code, mono);
}

/// The family the composer is typed in.
pub fn prompt_font(cx: &App) -> SharedString {
    match fonts().prompt {
        family if family.is_empty() => cx.theme().font_family.clone(),
        family => family.into(),
    }
}

/// The composer's text size; `None` leaves it to the interface.
pub fn prompt_font_size() -> Option<Pixels> {
    fonts().prompt_size.map(|size| px(f32::from(size)))
}

/// The terminal's text size: the code's, unless it has one of its own.
pub fn terminal_font_size(cx: &App) -> Pixels {
    fonts()
        .terminal_size
        .map_or(cx.theme().mono_font_size, |size| px(f32::from(size)))
}

/// The terminal's family.
pub fn terminal_font(cx: &App) -> SharedString {
    match fonts().terminal {
        family if family.is_empty() => cx.theme().mono_font_family.clone(),
        family => family.into(),
    }
}

/// Whether code blocks, diffs and file previews wrap long lines.
pub fn code_wrap() -> bool {
    WORD_WRAP.load(Ordering::Relaxed)
}

/// Shows a theme being edited, in the mode being edited.
pub fn preview(theme: &CustomTheme, dark: bool, window: &mut Window, cx: &mut App) {
    let id = format!("{CUSTOM_PREFIX}{}", theme.id);
    let custom = std::slice::from_ref(theme);
    let of = |dark| {
        look(&id, custom, dark)
            .unwrap_or_else(|| Look::plain(preset_scheme(ThemePreset::Perihelion, dark)))
    };
    set_looks(Some([of(false), of(true)]), None);
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    set_mode(mode, Some(window), cx);
}

/// The colours a theme picker draws of a theme in one mode.
#[derive(Clone, Copy)]
pub struct Preview {
    pub canvas: Hsla,
    pub sidebar: Hsla,
    pub surface: Hsla,
    pub accent_surface: Hsla,
    pub message: Hsla,
    pub action: Hsla,
}

/// Theme `id` in one mode; Perihelion's when the theme has no such mode.
pub fn preview_colors(id: &str, custom: &[CustomTheme], dark: bool) -> Preview {
    let s = look(id, custom, dark).map_or_else(
        || preset_scheme(ThemePreset::Perihelion, dark),
        |look| look.scheme,
    );
    Preview {
        canvas: solid(s.background),
        sidebar: solid(s.sidebar),
        surface: solid(s.surface),
        accent_surface: solid(s.secondary_hover),
        message: solid(s.message),
        action: solid(s.primary),
    }
}

/// Every colour role of a preset in one mode, to start a custom theme from.
pub fn preset_colors(preset: ThemePreset, dark: bool) -> ThemeColors {
    if let Some(table) = preset.roles(dark) {
        return colors_of_table(table);
    }
    let s = preset_scheme(preset, dark);
    let mut colors = colors_of_table(if dark {
        perihelion_engine::STANDARD_DARK
    } else {
        perihelion_engine::STANDARD_LIGHT
    });
    let hex = |c: u32| match c > 0xffffff {
        true => format!("#{c:08x}"),
        false => format!("#{c:06x}"),
    };
    let painted: &[(&[&str], u32)] = &[
        (&["canvas", "chrome"], s.background),
        (&["text"], s.foreground),
        (&["sidebar"], s.sidebar),
        (&["sidebarForeground"], s.sidebar_foreground),
        (&["sidebarMutedForeground"], s.sidebar_muted),
        (&["toolbar"], s.title_bar),
        (&["border", "toolbarBorder", "sidebarBorder"], s.border),
        (&["input"], s.input),
        (&["muted"], s.muted),
        (&["mutedForeground", "textMuted"], s.muted_foreground),
        (&["surfaceOverlay"], s.popover),
        (&["surface", "surfaceRaised"], s.surface),
        (&["secondary"], s.secondary),
        (&["messageSurface"], s.message),
        (&["accentSurface"], s.secondary_hover),
        (&["sidebarRowHover"], s.row_hover),
        (&["sidebarRowActive", "sidebarRowSelected"], s.row_active),
        (&["messageAction"], s.primary),
        (&["messageActionHover"], s.primary_hover),
        (&["messageActionForeground"], s.primary_foreground),
        (&["secondaryLabel"], s.text_secondary),
        (&["placeholder"], s.text_faint),
        (&["diffAdded"], s.added),
        (&["diffRemoved"], s.removed),
        (&["warning", "warningForeground"], s.warning),
        (&["fileIcon"], s.file),
        (&["terminalBackground"], s.terminal),
        (&["terminalForeground"], s.terminal_foreground),
        (&["terminalCursor"], s.terminal_cursor),
        (&["codeBackground"], s.inset),
        (&["accent", "focus"], s.accent),
    ];
    for &(roles, color) in painted {
        for &role in roles {
            colors.insert(role.to_owned(), hex(color));
        }
    }
    colors.insert(
        "terminalSelection".to_owned(),
        format!("#{:08x}", s.terminal_selection),
    );
    colors
}

/// Moves the old "Custom Color Overrides" into a custom theme of the theme on
/// screen, and picks it, so nobody loses their colours.
pub fn migrate_custom_colors(
    engine: &Engine,
    settings: &mut AppSettings,
) -> perihelion_engine::Result<()> {
    let old = settings.custom_theme_colors.clone();
    if old == perihelion_engine::CustomThemeColors::default() {
        return Ok(());
    }
    let custom = engine.custom_themes()?;
    // These colours were chosen on the theme an older version showed. One with a
    // single mode was just moved to that mode, which need not be the one shown now.
    let base = match (&settings.theme_light, &settings.theme_dark) {
        (Some(moved), None) | (None, Some(moved))
            if theme_modes(moved, &custom) != (true, true) =>
        {
            moved.clone()
        }
        _ => theme_for(settings, &custom, settings.dark_mode).to_owned(),
    };
    let (light, dark) = theme_modes(&base, &custom);
    let overrides: [(&str, &[&str]); 5] = [
        (&old.background, &["canvas", "chrome", "toolbar"]),
        (&old.sidebar, &["sidebar"]),
        (&old.surface, &["surface", "surfaceRaised"]),
        (
            &old.accent,
            &["accent", "messageAction", "messageActionHover"],
        ),
        (&old.foreground, &["text"]),
    ];
    let colors = |dark: bool| {
        let mut colors = match base.strip_prefix(CUSTOM_PREFIX) {
            Some(id) => custom
                .iter()
                .find(|theme| theme.id == id)
                .and_then(|theme| theme.colors(dark).cloned())
                .unwrap_or_default(),
            None => preset_colors(ThemePreset::from_id(&base), dark),
        };
        for (value, roles) in overrides {
            let Some(color) = parse_hex_color(value) else {
                continue;
            };
            let hex = format!("#{:06x}", u32::from(color) >> 8);
            for &role in roles {
                colors.insert(role.to_owned(), hex.clone());
            }
        }
        colors
    };
    if overrides
        .iter()
        .any(|(value, _)| parse_hex_color(value).is_some())
    {
        let added = engine.add_custom_theme(CustomTheme {
            name: "My colors".into(),
            light: light.then(|| colors(false)),
            dark: dark.then(|| colors(true)),
            ..CustomTheme::default()
        })?;
        let custom = engine.custom_themes()?;
        pick_theme(
            settings,
            &custom,
            &format!("{CUSTOM_PREFIX}{}", added.id),
            None,
        );
    }
    settings.custom_theme_colors = Default::default();
    engine.save_settings(settings)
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
pub fn apply_diff_colors(colors: perihelion_engine::DiffColors, cx: &mut App) {
    store_diff_colors(colors);
    // `set_mode` restores the theme's own green and red before they are replaced or kept.
    let mode = if cx.theme().is_dark() {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    set_mode(mode, None, cx);
}

fn store_diff_colors(colors: perihelion_engine::DiffColors) {
    BLUE_ORANGE.store(
        colors == perihelion_engine::DiffColors::BlueOrange,
        Ordering::Relaxed,
    );
}

/// The logo without its margin, drawn for `size` pixels: a big picture shrunk to an icon gets
/// ragged lines.
pub fn logo_image(size: f32) -> Arc<Image> {
    let svg = include_str!("../assets/logo-source.svg").replacen(
        "viewBox=\"0 0 128 128\"",
        &format!("viewBox=\"2 2 124 124\" width=\"{size}\" height=\"{size}\""),
        1,
    );
    Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()))
}

/// Every colour of one scheme. Solid colours are `0xRRGGBB`; the four
/// translucent overlays are `0xRRGGBBAA`.
#[derive(Clone, Copy, PartialEq)]
struct Scheme {
    dark: bool,
    background: u32,
    foreground: u32,
    sidebar: u32,
    sidebar_foreground: u32,
    /// Quieter text of the sidebar; 0 is that of the page.
    sidebar_secondary: u32,
    sidebar_muted: u32,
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
    /// Rows of the sidebar; 0 is the colour of any other list.
    row_hover: u32,
    row_active: u32,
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
    /// Raised cards (`Palette::surface`).
    surface: u32,
    /// The user's own messages.
    message: u32,
    terminal_foreground: u32,
    terminal_cursor: u32,
    /// Always `0xRRGGBBAA`.
    terminal_selection: u32,
    /// Error text on the canvas (`cx.theme().danger`).
    error_text: u32,
    /// The line around the composer.
    outline: u32,
}

/// Filled in by [`preset_scheme`] for the hand-written schemes.
const DERIVED: Scheme = Scheme {
    dark: false,
    background: 0,
    foreground: 0,
    sidebar: 0,
    sidebar_foreground: 0,
    sidebar_secondary: 0,
    sidebar_muted: 0,
    title_bar: 0,
    border: 0,
    input: 0,
    muted: 0,
    muted_foreground: 0,
    popover: 0,
    secondary: 0,
    secondary_hover: 0,
    list_hover: 0,
    list_active: 0,
    row_hover: 0,
    row_active: 0,
    primary: 0,
    primary_hover: 0,
    primary_foreground: 0,
    text_secondary: 0,
    text_faint: 0,
    added: 0,
    removed: 0,
    warning: 0,
    file: 0,
    terminal: 0,
    inset: 0,
    accent: 0,
    surface: 0,
    message: 0,
    terminal_foreground: 0,
    terminal_cursor: 0,
    terminal_selection: 0,
    error_text: 0,
    outline: 0,
};

// The surface, text and status values of the two default schemes follow T3
// Code's MIT-licensed web theme; see THIRD_PARTY_NOTICES.md.
const PERIHELION_DARK: Scheme = Scheme {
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
    outline: 0xffffff0d,
    ..DERIVED
};

const PERIHELION_LIGHT: Scheme = Scheme {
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
    row_hover: 0xfcfcfc,
    row_active: 0xffffff,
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
    outline: 0x01000014,
    ..DERIVED
};

const PERIHELION_FORGE: Scheme = Scheme {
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
    ..DERIVED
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
    ..DERIVED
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
    ..DERIVED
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
    ..DERIVED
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
    ..DERIVED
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
    ..DERIVED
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
    ..DERIVED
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
    ..DERIVED
};

/// The scheme for `preset`; see [`ThemePreset::has_both_modes`].
fn preset_scheme(preset: ThemePreset, dark: bool) -> Scheme {
    if let Some(roles) = preset.roles(dark) {
        return scheme_from(&colors_of_table(roles), dark);
    }
    let s = match preset {
        ThemePreset::PerihelionForge => PERIHELION_FORGE,
        ThemePreset::PerihelionNeutral if dark => NEUTRAL_DARK,
        ThemePreset::PerihelionNeutral => NEUTRAL_LIGHT,
        ThemePreset::OneDark => ONE_DARK,
        ThemePreset::TokyoNight => TOKYO_NIGHT,
        ThemePreset::CatppuccinMocha => CATPPUCCIN_MOCHA,
        ThemePreset::GruvboxDark => GRUVBOX_DARK,
        ThemePreset::SolarizedLight => SOLARIZED_LIGHT,
        _ if dark => PERIHELION_DARK,
        _ => PERIHELION_LIGHT,
    };
    let or = |own: u32, other: u32| if own == 0 { other } else { own };
    Scheme {
        sidebar_secondary: s.text_secondary,
        sidebar_muted: s.muted_foreground,
        row_hover: or(s.row_hover, s.list_hover),
        row_active: or(s.row_active, s.list_active),
        surface: s.popover,
        message: s.secondary,
        terminal_foreground: s.foreground,
        terminal_cursor: s.foreground,
        terminal_selection: (s.accent << 8) | 0x52,
        error_text: readable(s.removed, s.background),
        outline: or(s.outline, outline_of(&s)),
        ..s
    }
}

fn colors_of_table(table: &[(&str, &str)]) -> ThemeColors {
    table
        .iter()
        .filter_map(|&(role, value)| {
            Some((role.to_owned(), perihelion_engine::normalize_color(value)?))
        })
        .collect()
}

/// `#rrggbb[aa]` as colour and alpha.
fn channels(value: &str) -> Option<(u32, u8)> {
    let hex = value.strip_prefix('#')?;
    let n = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some((n, 0xff)),
        8 => Some((n >> 8, (n & 0xff) as u8)),
        _ => None,
    }
}

/// `color` at `alpha` over the opaque `base`.
fn composite(color: u32, alpha: u8, base: u32) -> u32 {
    let mix = |shift: u32| {
        let of = |c: u32| (c >> shift) & 0xff;
        let a = u32::from(alpha);
        ((of(color) * a + of(base) * (255 - a) + 127) / 255) << shift
    };
    mix(16) | mix(8) | mix(0)
}

/// A translucent colour as [`overlay`] reads it.
fn encode_wash(color: u32, alpha: u8) -> u32 {
    match alpha {
        0xff => color,
        // A zero red byte would read back as an opaque 24-bit colour.
        _ => (color.max(0x01_0000) << 8) | u32::from(alpha),
    }
}

/// The shadow under what lies over the page, as T3 Code draws it. GPUI's blur
/// is the deviation, half of the radius CSS names.
pub fn dialog_shadow(cx: &App) -> Vec<gpui_kit::BoxShadow> {
    let (alpha, blur, spread) = if cx.theme().is_dark() {
        (0.9, 36., -20.)
    } else {
        (0.65, 32., -24.)
    };
    vec![gpui_kit::BoxShadow {
        color: gpui_kit::black().opacity(alpha),
        offset: gpui_kit::point(px(0.), px(24.)),
        blur_radius: px(blur),
        spread_radius: px(spread),
        inset: false,
    }]
}

/// The line around what lies over the page.
pub fn dialog_line(cx: &App) -> Hsla {
    if cx.theme().is_dark() {
        gpui_kit::white().opacity(0.08)
    } else {
        cx.theme().foreground.opacity(0.1)
    }
}

/// The composer's line in a theme that names none: faint on a dark page.
fn outline_of(s: &Scheme) -> u32 {
    if !s.dark {
        return s.border;
    }
    let (input, alpha) = match s.input {
        input @ 0..=0xff_ffff => (input, 0xff),
        input => (input >> 8, input & 0xff),
    };
    composite(input, (alpha * 3 / 10) as u8, s.background)
}

/// `color` as text on `canvas`: kept where it reads, else moved until it does.
fn readable(color: u32, canvas: u32) -> u32 {
    let hex = |c: u32| format!("#{c:06x}");
    let made = perihelion_engine::readable_color(&hex(color), &hex(canvas), 4.5);
    channels(&made).map_or(color, |(color, _)| color)
}

/// Whether the two palettes paint any part of the app differently.
pub(crate) fn draws_differently(a: &ThemeColors, b: &ThemeColors, dark: bool) -> bool {
    scheme_from(a, dark) != scheme_from(b, dark)
}

/// A scheme from a theme's colour roles; missing ones take the default theme's.
fn scheme_from(colors: &ThemeColors, dark: bool) -> Scheme {
    let mut all = default_theme_colors(dark);
    all.extend(colors.iter().map(|(k, v)| (k.clone(), v.clone())));
    let base = preset_scheme(ThemePreset::Perihelion, dark);
    let raw = |role: &str| all.get(role).and_then(|value| channels(value));
    let canvas = raw("canvas").map_or(base.background, |(color, _)| color);
    let flat = |role: &str, fallback: u32| {
        raw(role).map_or(fallback, |(color, a)| composite(color, a, canvas))
    };
    let wash =
        |role: &str, fallback: u32| raw(role).map_or(fallback, |(color, a)| encode_wash(color, a));
    let terminal = flat("terminalBackground", canvas);
    let sidebar = flat("sidebar", canvas);
    let text_secondary = flat("secondaryLabel", base.text_secondary);
    // Without one of its own the sidebar has the page's.
    let sidebar_muted = match colors.contains_key("sidebarMutedForeground") {
        true => "sidebarMutedForeground",
        false => "mutedForeground",
    };
    let scheme = Scheme {
        dark,
        background: canvas,
        foreground: flat("text", base.foreground),
        sidebar,
        sidebar_foreground: flat("sidebarForeground", base.sidebar_foreground),
        sidebar_secondary: readable(text_secondary, sidebar),
        sidebar_muted: flat(sidebar_muted, base.sidebar_muted),
        title_bar: flat("toolbar", canvas),
        border: wash("border", base.border),
        input: wash("input", base.input),
        muted: flat("muted", base.muted),
        muted_foreground: flat("mutedForeground", base.muted_foreground),
        popover: flat("surfaceOverlay", base.popover),
        secondary: flat("secondary", base.secondary),
        secondary_hover: flat("accentSurface", base.secondary_hover),
        // A light theme's rows are lighter than the sidebar, and would not
        // show on the white of a menu.
        list_hover: if dark {
            wash("sidebarRowHover", base.list_hover)
        } else {
            base.list_hover
        },
        list_active: if dark {
            wash("sidebarRowActive", base.list_active)
        } else {
            base.list_active
        },
        row_hover: wash("sidebarRowHover", base.row_hover),
        row_active: wash("sidebarRowActive", base.row_active),
        primary: flat("messageAction", base.primary),
        primary_hover: flat("messageActionHover", base.primary_hover),
        primary_foreground: flat("messageActionForeground", base.primary_foreground),
        text_secondary,
        text_faint: flat("placeholder", base.text_faint),
        added: flat("diffAdded", base.added),
        removed: flat("diffRemoved", base.removed),
        warning: flat("warningForeground", base.warning),
        file: flat("fileIcon", base.file),
        terminal,
        inset: flat("codeBackground", base.inset),
        accent: flat("accent", base.accent),
        surface: flat("surface", base.popover),
        message: flat("messageSurface", base.secondary),
        terminal_foreground: flat("terminalForeground", base.foreground),
        terminal_cursor: flat("terminalCursor", base.foreground),
        terminal_selection: raw("terminalSelection").map_or(
            (base.accent << 8) | 0x52,
            // An opaque selection would hide the text under it.
            |(color, a)| (color << 8) | u32::from(if a == 0xff { 0x52 } else { a }),
        ),
        error_text: readable(flat("errorForeground", base.removed), canvas),
        outline: 0,
    };
    Scheme {
        outline: if dark {
            outline_of(&scheme)
        } else {
            wash("toolbarBorder", scheme.border)
        },
        ..scheme
    }
}

/// Switch the whole app to `mode` and apply Perihelion's surface overrides.
pub fn apply(mode: ThemeMode, window: Option<&mut Window>, cx: &mut App) {
    apply_preset(ThemePreset::Perihelion, mode, window, cx);
}

/// Apply `preset`. Single-mode presets ignore `mode` and use their own.
pub fn apply_preset(
    preset: ThemePreset,
    mode: ThemeMode,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    let own = preset.default_mode().is_dark();
    let of = |dark| {
        let dark = if preset.has_both_modes() { dark } else { own };
        Look::plain(preset_scheme(preset, dark))
    };
    set_looks(Some([of(false), of(true)]), None);
    set_mode(mode, window, cx);
}

/// Saves [`update_older_settings`] once, so a later choice stays. `settings`
/// keeps the changes when saving fails.
pub fn adopt_older_settings(
    engine: &Engine,
    settings: &mut AppSettings,
) -> perihelion_engine::Result<()> {
    if update_older_settings(engine, settings) {
        engine.save_settings(settings)?;
    }
    Ok(())
}

/// Changes what an older version saved and this one must not use as it is.
/// Whoever loads the settings calls it, in case the launch could not save it.
pub(crate) fn update_older_settings(engine: &Engine, settings: &mut AppSettings) -> bool {
    // An animated background was accepted once; it must not be drawn.
    let animated = settings.background_image.as_deref().is_some_and(|name| {
        crate::attachment_preview::is_animated_file(&engine.background_image_path(name))
    });
    if animated {
        settings.background_image = None;
    }
    let moved = move_single_mode(settings);
    animated || moved
}

/// Older versions showed a single-mode theme whatever `dark_mode` said. Moves
/// it to the theme of the mode it has. Returns whether it did.
fn move_single_mode(settings: &mut AppSettings) -> bool {
    let preset = ThemePreset::from_id(&settings.theme_preset);
    if settings.theme_preset.starts_with(CUSTOM_PREFIX)
        || preset.has_both_modes()
        || settings.theme_light.is_some()
        || settings.theme_dark.is_some()
    {
        return false;
    }
    // Following the system, the mode stays the system's.
    if !settings.follow_system_appearance {
        settings.dark_mode = preset.default_mode().is_dark();
    }
    pick_theme(settings, &[], preset.id(), None);
    settings.theme_preset = ThemePreset::default().id().to_owned();
    true
}

pub(crate) fn system_is_dark(window: &Window) -> bool {
    matches!(
        window.appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// Installs the themes the settings name for light and dark, then shows `mode`.
pub fn apply_settings(
    settings: &AppSettings,
    custom: &[CustomTheme],
    mode: ThemeMode,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    let of = |dark| {
        look(theme_for(settings, custom, dark), custom, dark)
            .unwrap_or_else(|| Look::plain(preset_scheme(ThemePreset::Perihelion, dark)))
    };
    let contrast = Some(settings.appearance_contrast);
    set_looks(Some([of(false), of(true)]), contrast);
    apply_fonts(settings, cx);
    store_diff_colors(settings.diff_colors);
    set_mode(mode, window, cx);
}

/// Shows the light or dark look in use.
pub fn set_mode(mode: ThemeMode, window: Option<&mut Window>, cx: &mut App) {
    let look = current_look(mode.is_dark());
    let mode = if look.scheme.dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, window, cx);
    // Colours are edited in a second step: `change` reloads the mode's theme
    // and would overwrite edits made in the same update.
    let size = interface_font_size(cx);
    update_theme(cx, |theme| {
        theme.font_size = size;
        write_colors(theme, &look.scheme);
        if let Some(highlight) =
            highlight_with(&theme.highlight_theme, look.scheme.dark, &look.syntax)
        {
            theme.highlight_theme = highlight;
        }
    });
}

/// Code colours for light and dark, from Pierre's `pierre-light` and `pierre-dark`
/// as T3 Code shows them: the light ones are darkened until they read on a
/// changed line. Names with a dot fall back to the part before it.
const CODE_COLORS: [(&str, &str, &str); 24] = [
    ("attribute", "#0e6944", "#60d199"),
    ("boolean", "#0b5267", "#68cdf2"),
    ("comment", "#5c5c5c", "#737373"),
    ("comment.doc", "#5c5c5c", "#737373"),
    ("constant", "#735b02", "#ffd452"),
    ("function", "#693acf", "#9d6afb"),
    ("keyword", "#b12251", "#ff678d"),
    ("label", "#7e540e", "#ffab16"),
    ("link_text", "#00609f", "#009fff"),
    ("link_uri", "#b12251", "#ff678d"),
    ("number", "#0b5267", "#68cdf2"),
    ("operator", "#006781", "#08c0ef"),
    ("preproc", "#b12251", "#ff678d"),
    ("property", "#8f4e17", "#ffa359"),
    ("punctuation", "#4b4b4b", "#636363"),
    ("string", "#106a2b", "#5ecc71"),
    ("string.escape", "#0b685b", "#61d5c0"),
    ("string.regex", "#0d6971", "#64d1db"),
    ("tag", "#a43d23", "#ff855e"),
    ("text.literal", "#106a2b", "#5ecc71"),
    ("title", "#a43d23", "#ff855e"),
    ("type", "#912ba7", "#d568ea"),
    ("variable", "#8f4e17", "#ffa359"),
    ("variable.special", "#7e540e", "#ffab16"),
];

/// `base` with the code colours of `dark` or light, and a theme's own over them.
fn highlight_with(
    base: &HighlightTheme,
    dark: bool,
    syntax: &ThemeSyntax,
) -> Option<Arc<HighlightTheme>> {
    let mut value = serde_json::to_value(base).ok()?;
    let tokens = value.pointer_mut("/style/syntax")?.as_object_mut()?;
    for (token, light_color, dark_color) in CODE_COLORS {
        let color = if dark { dark_color } else { light_color };
        tokens.insert(token.to_owned(), serde_json::json!({ "color": color }));
    }
    tokens["title"]["font_weight"] = 700.into();
    for (token, style) in syntax {
        tokens.insert(token.clone(), serde_json::to_value(style).ok()?);
    }
    serde_json::from_value(value).ok().map(Arc::new)
}

/// Writes `s`, and the chosen sizes and fonts, into `theme`.
fn write_colors(theme: &mut Theme, s: &Scheme) {
    let colors = &mut theme.colors;
    colors.background = solid(s.background);
    colors.foreground = solid(s.foreground);
    colors.sidebar = solid(s.sidebar);
    colors.sidebar_foreground = solid(s.sidebar_foreground);
    colors.sidebar_border = overlay(s.border);
    colors.sidebar_accent = overlay(s.row_active);
    colors.title_bar = solid(s.title_bar);
    colors.title_bar_border = overlay(s.border);
    colors.status_bar = solid(s.title_bar);
    colors.status_bar_border = overlay(s.border);
    colors.border = overlay(s.border);
    colors.input = overlay(s.input);
    colors.muted = solid(s.muted);
    colors.muted_foreground = solid(s.muted_foreground);
    // What a dialog lies over fades into the page.
    colors.overlay = solid(s.background).opacity(if s.dark { 0.64 } else { 0.6 });
    colors.popover = solid(s.popover);
    colors.secondary = solid(s.secondary);
    colors.secondary_hover = solid(s.secondary_hover);
    colors.list_hover = overlay(s.list_hover);
    colors.list_active = overlay(s.list_active);
    colors.list_active_border = Hsla::transparent_black();
    colors.primary = solid(s.primary);
    colors.primary_hover = solid(s.primary_hover);
    colors.primary_foreground = solid(s.primary_foreground);
    colors.danger = solid(s.error_text);
    // T3 Code's red, one for every theme, with white on it.
    let destroy = solid(if s.dark { 0xfb414a } else { 0xfb2c36 });
    colors.button_danger = destroy;
    colors.button_danger_hover = destroy.opacity(0.9);
    colors.button_danger_active = destroy.opacity(0.9);
    colors.button_danger_foreground = gpui_kit::white();
    if BLUE_ORANGE.load(Ordering::Relaxed) {
        // The diff viewer and editor read these two for added and removed lines.
        let (added, removed) = blue_orange(s.dark);
        colors.success = solid(added);
        colors.danger = solid(removed);
    }
    theme.mono_font_size = px(MONO_FONT_SIZE.load(Ordering::Relaxed) as f32);
    theme.radius = px(8.);
    // Dialogs, the only thing of the kit here that reads it.
    theme.radius_lg = px(16.);
    write_fonts(theme);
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
    /// The line around the composer.
    pub outline: Hsla,
    /// Quiet inline blocks: handoff lines, expanded traces.
    pub inset: Hsla,
    /// The user's own messages, one step above `surface`.
    pub message: Hsla,
    /// A row of the sidebar under the pointer, and the one that is open.
    pub row_hover: Hsla,
    pub row_active: Hsla,
    /// Work in progress.
    pub info: Hsla,
    /// Secondary text, between `foreground` and `muted_foreground`.
    pub text_secondary: Hsla,
    /// The faintest text: placeholders, line numbers.
    pub text_faint: Hsla,
    /// `text_secondary` and `muted_foreground` on the sidebar, which can be dark in a light theme.
    pub sidebar_secondary: Hsla,
    pub sidebar_muted: Hsla,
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
    pub terminal_foreground: Hsla,
    pub terminal_cursor: Hsla,
    pub terminal_selection: Hsla,
    /// Behind a match of "Find", and behind the selected one.
    pub find_match: Hsla,
    pub find_match_active: Hsla,
    /// Text on `find_match_active`.
    pub find_match_active_text: Hsla,
}

/// Background, raised-surface and accent swatches of `preset` in its default
/// mode, for theme pickers.
pub fn swatches(preset: ThemePreset) -> [Hsla; 3] {
    let s = preset_scheme(preset, preset.default_mode().is_dark());
    [solid(s.background), solid(s.surface), solid(s.accent)]
}

/// The palette for the theme in use in the app's current mode.
pub(crate) fn of_mode(dark: bool, cx: &App) -> (Theme, Palette) {
    if cx.theme().is_dark() == dark {
        return (cx.theme().clone(), palette(cx));
    }
    let mut theme = cx.theme().clone();
    let look = current_look(dark);
    let config = if dark {
        theme.dark_theme.clone()
    } else {
        theme.light_theme.clone()
    };
    theme.apply_config(&config);
    write_colors(&mut theme, &look.scheme);
    (theme, palette_of(&look.scheme))
}

pub fn palette(cx: &App) -> Palette {
    let dark = cx.theme().is_dark();
    let mut palette = palette_of(&current_look(dark).scheme);
    if BLUE_ORANGE.load(Ordering::Relaxed) {
        let (added, removed) = blue_orange(dark);
        let alpha = if dark { 0x21 } else { 0x1a };
        palette.added = solid(added);
        palette.added_surface = hsla(rgba((added << 8) | alpha));
        palette.removed = solid(removed);
    }
    palette
}

#[cfg(test)]
fn palette_for(preset: ThemePreset, dark: bool) -> Palette {
    palette_of(&preset_scheme(preset, dark))
}

fn palette_of(s: &Scheme) -> Palette {
    let alpha = if s.dark { 0x21 } else { 0x1a };
    Palette {
        surface: solid(s.surface),
        outline: overlay(s.outline),
        inset: solid(s.inset),
        message: solid(s.message),
        row_hover: overlay(s.row_hover),
        row_active: overlay(s.row_active),
        // Every scheme's file glyphs already are its informational blue.
        info: solid(s.file),
        text_secondary: solid(s.text_secondary),
        text_faint: solid(s.text_faint),
        sidebar_secondary: solid(s.sidebar_secondary),
        sidebar_muted: solid(s.sidebar_muted),
        accent: solid(s.accent),
        accent_surface: hsla(rgba((s.accent << 8) | alpha)),
        added: solid(s.added),
        removed: solid(s.removed),
        warning: solid(s.warning),
        warning_surface: hsla(rgba((s.warning << 8) | alpha)),
        added_surface: hsla(rgba((s.added << 8) | alpha)),
        file: solid(s.file),
        terminal: solid(s.terminal),
        terminal_foreground: solid(s.terminal_foreground),
        terminal_cursor: solid(s.terminal_cursor),
        terminal_selection: hsla(rgba(s.terminal_selection)),
        // T3 Code's `--app-theme-search-match-*` defaults.
        find_match: solid(if s.dark { 0x8c6c1f } else { 0xffde8b }),
        find_match_active: solid(0xeea52b),
        find_match_active_text: solid(0x21180a),
    }
}

/// The colour of each agent on the Usage page, T3 Code's `usageProviders.ts`.
/// Codex is the text colour there, so it follows the mode.
pub fn usage_color(provider: perihelion_engine::UsageProvider, cx: &App) -> Hsla {
    use perihelion_engine::UsageProvider;
    match provider {
        UsageProvider::Codex => cx.theme().foreground,
        UsageProvider::Claude => solid(0xd97757),
        UsageProvider::OpenCode => solid(0x5b9bbd),
        UsageProvider::Antigravity => solid(0x8c7bd1),
        UsageProvider::Pi => solid(0x4d9f8a),
        UsageProvider::Copilot => solid(0xbe62bb),
        UsageProvider::Muse => solid(0x0866ff),
        UsageProvider::Cursor => solid(0x8b8b8b),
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
    /// Cards; `cx.theme().radius_lg` is for what lies over the page.
    pub fn radius_lg() -> Pixels {
        px(12.)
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
    pub const INPUT_H_PX: f32 = 36.;
    pub const ROW_H_COMPACT_PX: f32 = 28.;
    pub const ROW_H_COMFORTABLE_PX: f32 = 34.;

    pub fn panel_header_h() -> Pixels {
        px(PANEL_HEADER_H_PX)
    }
    pub fn subbar_h() -> Pixels {
        px(SUBBAR_H_PX)
    }
    pub fn dock_tab_h() -> Pixels {
        px(DOCK_TAB_H_PX)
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

    // Panel and column widths
    pub const SIDEBAR_W_PX: f32 = 256.;
    pub const SIDEBAR_MIN_W_PX: f32 = 208.;
    pub const SIDEBAR_MAX_W_PX: f32 = 480.;
    pub const RIGHT_DOCK_W_PX: f32 = 540.;
    pub const RIGHT_DOCK_MIN_W_PX: f32 = 240.;
    pub const INSPECTOR_LIST_W_PX: f32 = 280.;
    pub const SETTINGS_RAIL_W_PX: f32 = 240.;
    pub const PAGE_MAX_W_PX: f32 = 896.;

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
    fn contrast_fades_and_strengthens_but_never_hides_text() {
        for preset in ThemePreset::all() {
            for dark in [false, true] {
                let s = preset_scheme(*preset, dark);
                assert!(contrasted(s, 100) == s);
                for contrast in [50, 200] {
                    let c = contrasted(s, contrast);
                    for (text, surface) in [
                        (c.foreground, c.background),
                        (c.muted_foreground, c.background),
                        (c.text_secondary, c.background),
                        (c.text_faint, c.background),
                        (c.sidebar_foreground, c.sidebar),
                        (c.sidebar_secondary, c.sidebar),
                        (c.sidebar_muted, c.sidebar),
                    ] {
                        assert_ne!(text, surface, "{preset:?} {dark} {contrast}");
                    }
                }
                let target = if s.dark { 0xffffff } else { 0 };
                assert_eq!(contrasted(s, 200).foreground, target);
                // A light theme can have a dark sidebar, and the other way round.
                for (sidebar, sidebar_foreground) in [
                    (0x000000, 0xcccccc),
                    (0x3f0e40, 0xd0c0d0),
                    (0x808080, 0xa0a0a0),
                    (0xf0f0f0, 0x333333),
                ] {
                    let s = Scheme {
                        sidebar,
                        sidebar_foreground,
                        sidebar_secondary: sidebar_foreground,
                        sidebar_muted: sidebar_foreground,
                        ..s
                    };
                    let of = perihelion_engine::luminance_of;
                    let texts: [fn(Scheme) -> u32; 3] = [
                        |s| s.sidebar_foreground,
                        |s| s.sidebar_secondary,
                        |s| s.sidebar_muted,
                    ];
                    for text in texts {
                        let away =
                            |contrast| (of(text(contrasted(s, contrast))) - of(sidebar)).abs();
                        for contrast in (60..=200).step_by(10) {
                            // Near the end it can be all black or white already.
                            assert!(
                                away(contrast) >= away(contrast - 10),
                                "{sidebar:x} {contrast}"
                            );
                        }
                        assert!(away(50) < away(100) && away(100) < away(150));
                    }
                }
                assert_ne!(contrasted(s, 50).border, s.border);
                assert_ne!(contrasted(s, 150).border, s.border);
            }
        }
    }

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
    }

    #[test]
    fn preset_ids_round_trip() {
        for preset in ThemePreset::all() {
            assert_eq!(ThemePreset::from_id(preset.id()), *preset);
            assert!(!preset.label().is_empty());
        }
        assert_eq!(ThemePreset::from_id("nope"), ThemePreset::Perihelion);
        assert_eq!(
            ThemePreset::from_id("perihelion-forge"),
            ThemePreset::Perihelion
        );
        assert_eq!(
            ThemePreset::from_id("perihelion-neutral"),
            ThemePreset::PerihelionNeutral
        );
    }

    #[test]
    fn default_mode_matches_scheme() {
        for preset in ThemePreset::all() {
            let dark = preset.default_mode().is_dark();
            assert_eq!(preset_scheme(*preset, dark).dark, dark, "{}", preset.id());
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
            perihelion_engine::AppSettings::default().theme_preset,
            ThemePreset::default().id()
        );
        assert!(ThemePreset::Perihelion.default_mode().is_dark());
        assert_eq!(preset_scheme(ThemePreset::Perihelion, true).background, 0);
        for preset in ThemePreset::all() {
            let both = preset_scheme(*preset, true).dark != preset_scheme(*preset, false).dark;
            assert_eq!(preset.has_both_modes(), both, "{}", preset.id());
        }
    }

    #[test]
    fn forge_keeps_its_copper_accent() {
        let forge = palette_for(ThemePreset::PerihelionForge, true);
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
    fn preset_colours_round_trip_into_a_custom_theme() {
        for preset in ThemePreset::all() {
            let dark = preset.default_mode().is_dark();
            let from = preset_scheme(*preset, dark);
            let to = scheme_from(&preset_colors(*preset, dark), dark);
            assert_eq!(to.background, from.background, "{}", preset.id());
            assert_eq!(to.foreground, from.foreground, "{}", preset.id());
            assert_eq!(to.surface, from.surface, "{}", preset.id());
            assert_eq!(to.accent, from.accent, "{}", preset.id());
            assert_eq!(to.primary, from.primary, "{}", preset.id());
            assert_eq!(to.added, from.added, "{}", preset.id());
        }
    }

    #[test]
    fn old_colour_overrides_become_a_custom_theme() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let mut settings = AppSettings {
            theme_preset: "forge".into(),
            ..AppSettings::default()
        };
        settings.custom_theme_colors.surface = "#112233".into();
        settings.custom_theme_colors.accent = "445566".into();
        migrate_custom_colors(&engine, &mut settings).unwrap();
        assert_eq!(settings.custom_theme_colors, Default::default());
        assert_eq!(engine.settings().unwrap(), settings);
        let custom = engine.custom_themes().unwrap();
        assert_eq!(custom.len(), 1);
        assert_eq!(theme_for(&settings, &custom, true), "custom:my-colors");
        let id = "custom:my-colors";
        let after = look(id, &custom, true).unwrap().scheme;
        let before = preset_scheme(ThemePreset::PerihelionForge, true);
        assert_eq!(after.surface, 0x112233);
        assert_eq!(after.accent, 0x445566);
        assert_eq!(after.background, before.background);
        assert_eq!(after.inset, before.inset);
        // Nothing to move the second time.
        migrate_custom_colors(&engine, &mut settings).unwrap();
        assert_eq!(engine.custom_themes().unwrap().len(), 1);
    }

    #[test]
    fn a_two_mode_theme_covers_both_and_a_single_mode_theme_only_its_own() {
        let mut settings = AppSettings::default();
        pick_theme(&mut settings, &[], "one-dark", None);
        assert_eq!(theme_for(&settings, &[], true), "one-dark");
        assert_eq!(theme_for(&settings, &[], false), "perihelion");
        pick_theme(&mut settings, &[], "solarized-light", None);
        assert_eq!(theme_for(&settings, &[], true), "one-dark");
        assert_eq!(theme_for(&settings, &[], false), "solarized-light");
        pick_theme(&mut settings, &[], "grove", None);
        assert_eq!(settings.theme_preset, "grove");
        assert_eq!(
            (&settings.theme_light, &settings.theme_dark),
            (&None, &None)
        );
        pick_theme(&mut settings, &[], "ocean", Some(false));
        assert_eq!(theme_for(&settings, &[], false), "ocean");
        assert_eq!(theme_for(&settings, &[], true), "grove");
    }

    #[test]
    fn an_older_single_mode_theme_is_moved_once_and_a_later_choice_stays() {
        for (id, was_dark) in [("solarized-light", false), ("one-dark", true)] {
            let data = tempfile::tempdir().unwrap();
            let engine = Engine::open(data.path()).unwrap();
            let mut settings = AppSettings {
                theme_preset: id.into(),
                follow_system_appearance: false,
                dark_mode: !was_dark,
                ..AppSettings::default()
            };
            adopt_older_settings(&engine, &mut settings).unwrap();
            assert_eq!(settings.dark_mode, was_dark, "{id}");
            assert_eq!(theme_for(&settings, &[], was_dark), id);
            assert_eq!(engine.settings().unwrap(), settings);
            // The user picks the other mode; the next launch keeps it.
            settings.dark_mode = !was_dark;
            engine.save_settings(&settings).unwrap();
            let mut next = engine.settings().unwrap();
            adopt_older_settings(&engine, &mut next).unwrap();
            assert_eq!(next.dark_mode, !was_dark, "{id}");
        }
    }

    #[test]
    fn a_system_users_first_light_or_dark_choice_stays() {
        for (id, own) in [("solarized-light", false), ("one-dark", true)] {
            let data = tempfile::tempdir().unwrap();
            let engine = Engine::open(data.path()).unwrap();
            let mut settings = AppSettings {
                theme_preset: id.into(),
                follow_system_appearance: true,
                dark_mode: !own,
                ..AppSettings::default()
            };
            adopt_older_settings(&engine, &mut settings).unwrap();
            assert_eq!(settings.dark_mode, !own, "{id}");
            assert_eq!(theme_for(&settings, &[], own), id);
            assert_eq!(engine.settings().unwrap(), settings);
            // The user picks the other mode than the theme's.
            settings.follow_system_appearance = false;
            engine.save_settings(&settings).unwrap();
            let mut next = engine.settings().unwrap();
            adopt_older_settings(&engine, &mut next).unwrap();
            assert_eq!(next.dark_mode, !own, "{id}");
        }
    }

    #[test]
    fn overrides_stay_on_the_single_mode_theme_they_were_made_for() {
        for (id, own) in [("solarized-light", false), ("one-dark", true)] {
            let data = tempfile::tempdir().unwrap();
            let engine = Engine::open(data.path()).unwrap();
            let mut settings = AppSettings {
                theme_preset: id.into(),
                follow_system_appearance: true,
                dark_mode: !own,
                ..AppSettings::default()
            };
            settings.custom_theme_colors.accent = "#445566".into();
            adopt_older_settings(&engine, &mut settings).unwrap();
            migrate_custom_colors(&engine, &mut settings).unwrap();
            let custom = engine.custom_themes().unwrap();
            assert_eq!(theme_for(&settings, &custom, own), "custom:my-colors");
            assert_eq!(theme_for(&settings, &custom, !own), "perihelion");
            let after = look("custom:my-colors", &custom, own).unwrap().scheme;
            let before = preset_scheme(ThemePreset::from_id(id), own);
            assert_eq!(after.accent, 0x445566, "{id}");
            assert_eq!(after.background, before.background, "{id}");
        }
    }

    #[test]
    fn a_missing_or_one_sided_custom_theme_falls_back() {
        let custom = [CustomTheme {
            id: "mine".into(),
            name: "Mine".into(),
            dark: Some([("canvas".to_owned(), "#102030".to_owned())].into()),
            ..CustomTheme::default()
        }];
        assert_eq!(theme_modes("custom:mine", &custom), (false, true));
        assert_eq!(theme_modes("custom:gone", &custom), (false, false));
        let mut settings = AppSettings {
            theme_preset: "custom:mine".into(),
            ..AppSettings::default()
        };
        assert_eq!(theme_for(&settings, &custom, true), "custom:mine");
        assert_eq!(theme_for(&settings, &custom, false), "perihelion");
        settings.theme_preset = "custom:gone".into();
        assert_eq!(theme_for(&settings, &custom, true), "perihelion");
        let dark = look("custom:mine", &custom, true).unwrap().scheme;
        assert_eq!(dark.background, 0x102030);
    }

    #[test]
    fn theme_roles_paint_their_tokens() {
        let orchid = preset_scheme(ThemePreset::Orchid, true);
        let roles = colors_of_table(perihelion_engine::ORCHID_DARK);
        assert_eq!(orchid.background, channels(&roles["canvas"]).unwrap().0);
        assert_ne!(orchid.background, orchid.foreground);
        // Alpha over a black canvas stays a wash, and never reads as opaque.
        assert_eq!(encode_wash(0x00_10_20, 0x80) & 0xff, 0x80);
        assert!(encode_wash(0x00_10_20, 0x80) > 0xff_ffff);
        assert_eq!(composite(0xffffff, 0x80, 0), 0x808080);
    }

    #[test]
    fn code_colours_follow_the_mode_and_a_theme_lays_its_own_over_them() {
        let base = HighlightTheme::default_dark();
        let plain = ThemeSyntax::default();
        let color = |theme: &HighlightTheme, token: &str| theme.style.syntax.style(token)?.color;
        let dark = highlight_with(&base, true, &plain).expect("valid code colours");
        let light = highlight_with(&base, false, &plain).expect("valid code colours");
        for (token, on_light, on_dark) in CODE_COLORS {
            let parse = |hex: &str| Some(hsla(Rgba::try_from(hex).unwrap()));
            assert_eq!(color(&light, token), parse(on_light), "{token}");
            assert_eq!(color(&dark, token), parse(on_dark), "{token}");
        }

        let syntax = ThemeSyntax::from([(
            "keyword".to_owned(),
            perihelion_engine::SyntaxStyle {
                color: Some("#ff0000".into()),
                ..Default::default()
            },
        )]);
        let own = highlight_with(&base, true, &syntax).expect("valid code colours");
        assert_ne!(color(&own, "keyword"), color(&dark, "keyword"));
        assert_eq!(color(&own, "string"), color(&dark, "string"));
    }

    #[test]
    fn palette_follows_preset() {
        let a = palette_for(ThemePreset::TokyoNight, true);
        let b = palette_for(ThemePreset::SolarizedLight, false);
        assert_ne!(a.added, b.added);
        assert_ne!(a.terminal, b.terminal);
    }

    #[test]
    fn the_composers_line_is_faint_on_a_dark_page_and_the_border_on_a_light_one() {
        let dark = palette_for(ThemePreset::Perihelion, true);
        assert_eq!(dark.outline, hsla(rgba(0xffffff0d)));
        let light = preset_scheme(ThemePreset::SolarizedLight, false);
        assert_eq!(light.outline, light.border);
        let s = Scheme {
            background: 0x000000,
            input: 0xffffff,
            dark: true,
            ..DERIVED
        };
        assert_eq!(outline_of(&s), 0x4c4c4c);
    }

    #[test]
    fn error_text_reads_on_the_canvas_of_every_theme() {
        let luminance = |c: u32| {
            let part = |shift: u32| {
                let v = f64::from((c >> shift) & 0xff) / 255.;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * part(16) + 0.7152 * part(8) + 0.0722 * part(0)
        };
        let check = |s: Scheme, name: &str| {
            let (a, b) = (luminance(s.error_text), luminance(s.background));
            let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            assert!(ratio >= 4.5, "{name} dark={}: {ratio:.2}", s.dark);
        };
        for preset in ThemePreset::all() {
            for dark in [false, true] {
                check(preset_scheme(*preset, dark), preset.id());
            }
        }
        // A dark theme file without an `error` role, on its own canvases.
        for canvas in ["#000000", "#1e1e2e", "#3a3a3a"] {
            let file = format!(
                r##"{{"version":1,"name":"Ink","appearance":"dark","colors":{{"canvas":"{canvas}"}}}}"##
            );
            let theme = perihelion_engine::parse_theme_import(&file).unwrap().theme;
            check(scheme_from(theme.dark.as_ref().unwrap(), true), canvas);
        }
    }
}
