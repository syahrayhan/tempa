//! Colour parsing and the palette maths of T3 Code's `themeColors.ts`: OKLCH,
//! contrast, and the roles derived from a canvas and an accent.

use std::collections::BTreeMap;

use crate::theme_palettes::{ORCHID_DARK, ORCHID_LIGHT};

/// A theme's colours: role name to `#rrggbb` or `#rrggbbaa`.
pub type ThemeColors = BTreeMap<String, String>;

/// sRGB channels, 0..=255.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rgb {
    pub r: f64,
    pub g: f64,
    pub b: f64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Oklch {
    pub l: f64,
    pub c: f64,
    pub h: f64,
}

pub(crate) const WHITE: Rgb = rgb8(255, 255, 255);
pub(crate) const BLACK: Rgb = rgb8(0, 0, 0);
const LIGHT_FOREGROUND: Rgb = rgb8(255, 250, 255);
const DARK_FOREGROUND: Rgb = rgb8(36, 21, 35);

const fn rgb8(r: u8, g: u8, b: u8) -> Rgb {
    Rgb {
        r: r as f64,
        g: g as f64,
        b: b as f64,
    }
}

/// A role table as a colour map, in `#rrggbb`.
pub(crate) fn colors_from_table(table: &[(&str, &str)]) -> ThemeColors {
    table
        .iter()
        .map(|&(role, value)| (role.to_owned(), normalize_color(value).unwrap_or_default()))
        .collect()
}

/// What a theme file's missing roles take: T3's first built-in palette.
pub fn default_theme_colors(dark: bool) -> ThemeColors {
    colors_from_table(if dark { ORCHID_DARK } else { ORCHID_LIGHT })
}

/// A CSS colour literal as `#rrggbb[aa]`; `None` for anything else. Accepts
/// hex, `rgb()`, `hsl()`, `oklab()`, `oklch()`, `black`, `white` and
/// `transparent`.
pub fn normalize_color(value: &str) -> Option<String> {
    let (color, alpha) = parse(value)?;
    Some(with_alpha(oklch_to_rgb(color), alpha))
}

pub(crate) fn hex(color: Rgb) -> String {
    let byte = |v: f64| v.clamp(0., 255.).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        byte(color.r),
        byte(color.g),
        byte(color.b)
    )
}

fn with_alpha(color: Rgb, alpha: f64) -> String {
    let byte = (alpha.clamp(0., 1.) * 255.).round() as u8;
    if byte == 255 {
        hex(color)
    } else {
        format!("{}{byte:02x}", hex(color))
    }
}

/// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`, without the `#`.
pub(crate) fn hex_channels(hex: &str) -> Option<(Rgb, f64)> {
    if !matches!(hex.len(), 3 | 4 | 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let short = hex.len() <= 4;
    let at = |ix: usize| {
        let part = if short {
            &hex[ix..=ix]
        } else {
            &hex[ix * 2..ix * 2 + 2]
        };
        let value = u8::from_str_radix(part, 16).ok()?;
        Some(if short { value * 17 } else { value })
    };
    let alpha = if matches!(hex.len(), 4 | 8) {
        f64::from(at(3)?) / 255.
    } else {
        1.
    };
    Some((rgb8(at(0)?, at(1)?, at(2)?), alpha))
}

/// The colour of a normalized value; `fallback` when it isn't one.
pub(crate) fn rgb_of(value: &str, fallback: Rgb) -> Rgb {
    parse(value).map_or(fallback, |(color, _)| oklch_to_rgb(color))
}

fn parse(value: &str) -> Option<(Oklch, f64)> {
    let value = value.trim();
    // Longer than any colour literal; keeps hostile input cheap.
    if value.len() > 100 {
        return None;
    }
    if let Some(digits) = value.strip_prefix('#') {
        let (color, alpha) = hex_channels(digits)?;
        return Some((rgb_to_oklch(color), alpha));
    }
    let lower = value.to_ascii_lowercase();
    match lower.as_str() {
        "white" => return Some((rgb_to_oklch(WHITE), 1.)),
        "black" => return Some((rgb_to_oklch(BLACK), 1.)),
        "transparent" => return Some((rgb_to_oklch(BLACK), 0.)),
        _ => {}
    }
    let (name, body) = lower.strip_suffix(')')?.split_once('(')?;
    let parts: Vec<&str> = body
        .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
        .filter(|part| !part.is_empty())
        .collect();
    if !matches!(parts.len(), 3 | 4) {
        return None;
    }
    // A number, or a percentage of `full`; `none` is zero.
    let number = |part: &str, full: f64| -> Option<f64> {
        if part == "none" {
            return Some(0.);
        }
        let value = match part.strip_suffix('%') {
            Some(percent) => percent.parse::<f64>().ok()? / 100. * full,
            None => part.strip_suffix("deg").unwrap_or(part).parse().ok()?,
        };
        value.is_finite().then_some(value)
    };
    let alpha = match parts.get(3) {
        Some(part) => number(part, 1.)?.clamp(0., 1.),
        None => 1.,
    };
    let color = match name.trim() {
        "rgb" | "rgba" => rgb_to_oklch(Rgb {
            r: number(parts[0], 255.)?.clamp(0., 255.),
            g: number(parts[1], 255.)?.clamp(0., 255.),
            b: number(parts[2], 255.)?.clamp(0., 255.),
        }),
        "hsl" | "hsla" => rgb_to_oklch(hsl_to_rgb(
            number(parts[0], 360.)?,
            number(parts[1], 100.)?.clamp(0., 100.) / 100.,
            number(parts[2], 100.)?.clamp(0., 100.) / 100.,
        )),
        "oklch" => Oklch {
            l: number(parts[0], 1.)?.clamp(0., 1.),
            c: number(parts[1], 0.4)?.max(0.),
            h: number(parts[2], 360.)?,
        },
        "oklab" => {
            let l = number(parts[0], 1.)?.clamp(0., 1.);
            let (a, b) = (number(parts[1], 0.4)?, number(parts[2], 0.4)?);
            Oklch {
                l,
                c: a.hypot(b),
                h: b.atan2(a).to_degrees(),
            }
        }
        _ => return None,
    };
    Some((color, alpha))
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> Rgb {
    let a = s * l.min(1. - l);
    let channel = |n: f64| {
        let k = (n + h.rem_euclid(360.) / 30.) % 12.;
        (l - a * (k - 3.).min(9. - k).clamp(-1., 1.)) * 255.
    };
    Rgb {
        r: channel(0.),
        g: channel(8.),
        b: channel(4.),
    }
}

fn srgb_to_linear(channel: f64) -> f64 {
    let c = channel / 255.;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(channel: f64) -> f64 {
    let c = if channel <= 0.003_130_8 {
        channel * 12.92
    } else {
        1.055 * channel.powf(1. / 2.4) - 0.055
    };
    c.clamp(0., 1.) * 255.
}

pub(crate) fn rgb_to_oklch(color: Rgb) -> Oklch {
    let (r, g, b) = (
        srgb_to_linear(color.r),
        srgb_to_linear(color.g),
        srgb_to_linear(color.b),
    );
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    let a = 1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s;
    let bb = 0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s;
    Oklch {
        l: 0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
        c: a.hypot(bb),
        h: bb.atan2(a).to_degrees(),
    }
}

fn oklch_to_linear(color: Oklch) -> [f64; 3] {
    let h = color.h.to_radians();
    let (a, b) = (color.c * h.cos(), color.c * h.sin());
    let l = (color.l + 0.396_337_777_4 * a + 0.215_803_757_3 * b).powi(3);
    let m = (color.l - 0.105_561_345_8 * a - 0.063_854_172_8 * b).powi(3);
    let s = (color.l - 0.089_484_177_5 * a - 1.291_485_548 * b).powi(3);
    [
        4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s,
        -1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s,
        -0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701 * s,
    ]
}

/// Rounded sRGB, lowering the chroma until the colour fits the gamut.
pub(crate) fn oklch_to_rgb(color: Oklch) -> Rgb {
    let fits = |c: f64| {
        oklch_to_linear(Oklch { c, ..color })
            .iter()
            .all(|v| (-0.0001..=1.0001).contains(v))
    };
    let chroma = if fits(color.c) {
        color.c
    } else {
        let (mut low, mut high) = (0., color.c);
        for _ in 0..40 {
            let mid = (low + high) / 2.;
            if fits(mid) {
                low = mid;
            } else {
                high = mid;
            }
        }
        low
    };
    let [r, g, b] = oklch_to_linear(Oklch { c: chroma, ..color });
    // The nudge keeps a channel that started on a half from rounding down.
    let channel = |v| (linear_to_srgb(v) + 1e-4).round();
    Rgb {
        r: channel(r),
        g: channel(g),
        b: channel(b),
    }
}

pub(crate) fn mix(base: Rgb, overlay: Rgb, amount: f64) -> Rgb {
    Rgb {
        r: base.r + (overlay.r - base.r) * amount,
        g: base.g + (overlay.g - base.g) * amount,
        b: base.b + (overlay.b - base.b) * amount,
    }
}

/// CSS's `color-mix(in oklab, base, other amount)` on `0xRRGGBB` colours.
pub fn mix_oklab(base: u32, other: u32, amount: f64) -> u32 {
    let lab = |color: u32| {
        let [_, r, g, b] = color.to_be_bytes();
        let Oklch { l, c, h } = rgb_to_oklch(rgb8(r, g, b));
        let h = h.to_radians();
        [l, c * h.cos(), c * h.sin()]
    };
    let (base, other) = (lab(base), lab(other));
    let [l, a, b] = std::array::from_fn(|i| base[i] + (other[i] - base[i]) * amount);
    let rgb = oklch_to_rgb(Oklch {
        l,
        c: a.hypot(b),
        h: b.atan2(a).to_degrees().rem_euclid(360.),
    });
    let channel = |value: f64| value.round().clamp(0., 255.) as u32;
    (channel(rgb.r) << 16) | (channel(rgb.g) << 8) | channel(rgb.b)
}

/// How light `0xRRGGBB` is, from 0 to 1, as WCAG counts it.
pub fn luminance_of(color: u32) -> f64 {
    let channel = |shift: u32| f64::from((color >> shift) & 0xff);
    luminance(Rgb {
        r: channel(16),
        g: channel(8),
        b: channel(0),
    })
}

pub(crate) fn luminance(color: Rgb) -> f64 {
    let linear = |v: f64| {
        let v = v / 255.;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

pub(crate) fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Whether text on `color` should be light: black and white contrast it equally
/// at luminance 0.179.
pub(crate) fn is_dark(color: Rgb) -> bool {
    luminance(color) < 0.179
}

/// Moves only the lightness until `base` reads on `surface`.
fn solve_lightness(base: Oklch, surface: Rgb, min: f64, lighter: bool) -> Oklch {
    let reads = |color: Oklch| contrast(oklch_to_rgb(color), surface) >= min;
    if reads(base) {
        return base;
    }
    let (mut low, mut high) = if lighter { (base.l, 1.) } else { (0., base.l) };
    for _ in 0..18 {
        let mid = (low + high) / 2.;
        if reads(Oklch { l: mid, ..base }) == lighter {
            high = mid;
        } else {
            low = mid;
        }
    }
    Oklch {
        l: if lighter { high } else { low },
        ..base
    }
}

/// `color`, lightened or darkened along its hue until it reads on `surface`.
pub(crate) fn readable_on(color: &str, surface: Rgb, min: f64) -> String {
    let Some((parsed, _)) = parse(color) else {
        return color.to_owned();
    };
    if contrast(oklch_to_rgb(parsed), surface) >= min {
        return color.to_owned();
    }
    hex(oklch_to_rgb(solve_lightness(
        parsed,
        surface,
        min,
        is_dark(surface),
    )))
}

/// [`readable_on`] for a caller that has its surface as `#rrggbb`.
pub fn readable_color(color: &str, surface: &str, min: f64) -> String {
    readable_on(color, rgb_of(surface, rgb8(0, 0, 0)), min)
}

fn readable_foreground(background: Rgb) -> Rgb {
    let light = contrast(background, LIGHT_FOREGROUND);
    let dark = contrast(background, DARK_FOREGROUND);
    if light.max(dark) >= 4.5 {
        return if light >= dark {
            LIGHT_FOREGROUND
        } else {
            DARK_FOREGROUND
        };
    }
    if contrast(background, WHITE) >= contrast(background, BLACK) {
        WHITE
    } else {
        BLACK
    }
}

/// `foreground` softened toward `background` as far as `minimum` allows.
fn readable_text(background: Rgb, foreground: Rgb, minimum: f64) -> Rgb {
    let (mut readable, mut low, mut high) = (foreground, 0., 1.);
    for _ in 0..12 {
        let amount = (low + high) / 2.;
        let candidate = mix(foreground, background, amount);
        if contrast(candidate, background) >= minimum {
            readable = candidate;
            low = amount;
        } else {
            high = amount;
        }
    }
    readable
}

fn muted_text(background: Rgb, foreground: Rgb) -> Rgb {
    let target = if is_dark(background) { 5.082 } else { 4.705 };
    readable_text(background, foreground, target)
}

/// Error and warning roles for `canvas`, readable on their tinted surfaces.
fn status_colors(colors: &mut ThemeColors, canvas: Rgb) {
    let dark = is_dark(canvas);
    let standard = if dark {
        ["#fb414a", "#ff6467", "#fe9a00", "#ffb900"]
    } else {
        ["#fb2c36", "#c10007", "#fe9a00", "#bb4d00"]
    };
    let amount = if dark { 0.16 } else { 0.08 };
    for (name, main, foreground) in [
        ("error", standard[0], standard[1]),
        ("warning", standard[2], standard[3]),
    ] {
        let surface = mix(canvas, rgb_of(main, canvas), amount);
        let foreground =
            solve_lightness(rgb_to_oklch(rgb_of(foreground, canvas)), surface, 4.6, dark);
        colors.insert(name.to_owned(), main.to_owned());
        colors.insert(format!("{name}Foreground"), hex(oklch_to_rgb(foreground)));
        colors.insert(format!("{name}Surface"), hex(surface));
    }
}

/// A whole palette from a background and an accent, as T3's
/// `createVividThemeColors` builds it.
pub fn vivid_theme_colors(dark_base: bool, background: &str, accent_value: &str) -> ThemeColors {
    let mut colors = default_theme_colors(dark_base);
    let canvas_rgb = rgb_of(
        background,
        if dark_base {
            rgb8(24, 15, 27)
        } else {
            rgb8(250, 245, 250)
        },
    );
    let accent_rgb = rgb_of(accent_value, rgb8(168, 67, 112));
    let canvas = rgb_to_oklch(canvas_rgb);
    let accent = rgb_to_oklch(accent_rgb);
    let dark = is_dark(canvas_rgb);
    let hue = if accent.c < 0.02 { canvas.h } else { accent.h };
    let tint = (accent.c * 0.22).clamp(0.008, 0.045);
    let step = if dark { 1. } else { -1. };
    let at = |delta: f64, chroma: f64| Oklch {
        l: (canvas.l + step * delta).clamp(0.05, 0.98),
        c: chroma,
        h: hue,
    };
    let pick = |d: f64, l: f64| if dark { d } else { l };
    let capped = |max: f64, factor: f64| (accent.c * factor).min(max);

    let text_base = Oklch {
        l: if dark { 0.95 } else { 0.2 },
        c: capped(0.035, 0.25),
        h: hue,
    };
    let text = oklch_to_rgb(solve_lightness(text_base, canvas_rgb, 7., dark));
    let text_muted = muted_text(canvas_rgb, text);
    let action = Oklch {
        l: (accent.l + pick(0.06, -0.02)).clamp(0.35, 0.85),
        c: (accent.c * 0.9).max(0.06),
        h: (hue + 50.) % 360.,
    };
    let action_rgb = oklch_to_rgb(action);
    let sidebar = oklch_to_rgb(at(0.045, tint * 1.4));
    let surface_raised = oklch_to_rgb(at(0.05, tint));
    let secondary = at(pick(0.1, 0.06), capped(0.09, 0.5));
    let muted = at(pick(0.06, 0.04), capped(0.06, 0.35));
    let accent_surface = at(pick(0.13, 0.08), capped(0.11, 0.55));
    let message_surface = at(pick(0.16, 0.1), capped(0.13, 0.6));
    let update_surface = at(pick(0.14, 0.09), capped(0.12, 0.55));
    let foreground_on = |surface: Rgb| oklch_to_rgb(solve_lightness(text_base, surface, 4.6, dark));
    let search = oklch_to_rgb(at(0.22, accent.c.min(0.12)));
    let search_active = oklch_to_rgb(at(0.4, accent.c.min(0.18)));
    let action_hover = Oklch {
        l: action.l + pick(0.06, -0.06),
        ..action
    };

    status_colors(&mut colors, canvas_rgb);
    let mut set = |role: &str, value: Rgb| {
        colors.insert(role.to_owned(), hex(value));
    };
    let tone = oklch_to_rgb;
    set("canvas", canvas_rgb);
    set("chrome", canvas_rgb);
    set("toolbar", canvas_rgb);
    set("toolbarForeground", text);
    set(
        "toolbarBorder",
        tone(at(pick(0.14, 0.1), capped(0.08, 0.4))),
    );
    set("toolbarControl", tone(at(pick(0.09, 0.05), tint * 1.3)));
    set("toolbarControlForeground", text);
    set(
        "toolbarControlHover",
        tone(at(pick(0.14, 0.09), tint * 1.6)),
    );
    set("surface", tone(at(0.015, tint)));
    set("surfaceRaised", surface_raised);
    set("surfaceOverlay", tone(at(0.075, tint)));
    set("text", text);
    set("textMuted", text_muted);
    set("border", tone(at(pick(0.16, 0.12), capped(0.07, 0.35))));
    set("input", tone(at(pick(0.21, 0.16), capped(0.08, 0.4))));
    set("focus", accent_rgb);
    set("accent", accent_rgb);
    set("accentForeground", readable_foreground(accent_rgb));
    set("secondary", tone(secondary));
    set("secondaryForeground", foreground_on(tone(secondary)));
    set("muted", tone(muted));
    set("mutedForeground", readable_text(tone(muted), text, 4.6));
    set("placeholder", readable_text(surface_raised, text, 4.6));
    set("secondaryLabel", text_muted);
    set("iconMuted", text_muted);
    set("update", accent_rgb);
    set("updateForeground", foreground_on(tone(update_surface)));
    set("updateSurface", tone(update_surface));
    set("accentSurface", tone(accent_surface));
    set(
        "accentSurfaceForeground",
        foreground_on(tone(accent_surface)),
    );
    set("messageSurface", tone(message_surface));
    set("messageForeground", foreground_on(tone(message_surface)));
    set("messageAction", action_rgb);
    set("messageActionForeground", readable_foreground(action_rgb));
    set("messageActionHover", tone(action_hover));
    set("codeBackground", tone(at(0.035, tint * 0.8)));
    set("codeForeground", text);
    set("searchMatchBackground", search);
    set("searchMatchForeground", readable_foreground(search));
    set("searchMatchActiveBackground", search_active);
    set(
        "searchMatchActiveForeground",
        readable_foreground(search_active),
    );
    set("sidebar", sidebar);
    set("sidebarForeground", foreground_on(sidebar));
    set("sidebarMutedForeground", muted_text(sidebar, text));
    set(
        "sidebarControlSurface",
        tone(at(pick(0.1, 0.07), tint * 1.5)),
    );
    set(
        "sidebarRowHover",
        tone(at(pick(0.08, 0.06), capped(0.08, 0.45))),
    );
    set(
        "sidebarRowActive",
        tone(at(pick(0.12, 0.09), capped(0.1, 0.55))),
    );
    set(
        "sidebarRowSelected",
        tone(at(pick(0.14, 0.1), capped(0.11, 0.6))),
    );
    set(
        "sidebarBorder",
        tone(at(pick(0.17, 0.12), capped(0.08, 0.4))),
    );
    set("terminalBackground", canvas_rgb);
    set("terminalForeground", text);
    set("terminalCursor", accent_rgb);
    set(
        "terminalSelection",
        tone(at(pick(0.18, 0.12), capped(0.12, 0.55))),
    );
    set("terminalScrollbar", tone(at(pick(0.22, 0.16), tint)));
    set("terminalScrollbarHover", tone(at(pick(0.3, 0.22), tint)));
    colors
}

/// Sets `role` to `value` and recolours the roles that follow it, so text on a
/// surface stays readable. Ports T3 Code's `updateThemeColorFamily`.
pub fn update_theme_color(colors: &mut ThemeColors, dark: bool, role: &str, value: &str) {
    let Some((parsed, alpha)) = parse(value) else {
        return;
    };
    let chosen = oklch_to_rgb(parsed);
    let value = with_alpha(chosen, alpha);
    let fallback = if dark {
        rgb8(24, 15, 27)
    } else {
        rgb8(250, 245, 250)
    };
    let of = |colors: &ThemeColors, role: &str, fallback: Rgb| {
        colors.get(role).map_or(fallback, |v| rgb_of(v, fallback))
    };
    let canvas = of(colors, "canvas", fallback);
    let accent = of(colors, "accent", rgb8(168, 67, 112));
    let sidebar = of(colors, "sidebar", canvas);
    // The chosen colour as it looks over `base`.
    let over = |base: Rgb| mix(base, chosen, alpha);
    let on_canvas = over(canvas);
    let text_on = |surface: Rgb| hex(readable_foreground(surface));
    let tone_on = |surface: Rgb| readable_on(&hex(chosen), surface, 4.6);
    let mut set = |role: &str, value: String| {
        colors.insert(role.to_owned(), value);
    };
    let same: &[&str] = match role {
        "canvas" => &["canvas", "chrome", "toolbar"],
        "text" => &["text", "toolbarForeground", "toolbarControlForeground"],
        "mutedForeground" => &[
            "textMuted",
            "mutedForeground",
            "placeholder",
            "secondaryLabel",
            "iconMuted",
            "sidebarMutedForeground",
        ],
        "border" => &["border", "toolbarBorder", "sidebarBorder"],
        "secondary" => &["secondary", "muted", "toolbarControl"],
        "accentSurface" => &["accentSurface", "toolbarControlHover"],
        "accent" => &["accent", "focus", "update", "terminalCursor"],
        "sidebarRowSelected" => &["sidebarRowSelected"],
        _ => &[],
    };
    for &follower in same {
        set(follower, value.clone());
    }
    match role {
        "secondary" => set("secondaryForeground", text_on(on_canvas)),
        "accentSurface" => set("accentSurfaceForeground", text_on(on_canvas)),
        "accent" => {
            let update = mix(canvas, on_canvas, if is_dark(canvas) { 0.32 } else { 0.16 });
            set("accentForeground", text_on(on_canvas));
            set("updateForeground", tone_on(update));
            set("updateSurface", hex(update));
        }
        "messageAction" => {
            let foreground = readable_foreground(on_canvas);
            // The hover moves away from the text colour: a light label darkens it.
            let away = if foreground == LIGHT_FOREGROUND || foreground == WHITE {
                BLACK
            } else {
                WHITE
            };
            set(role, value);
            set("messageActionForeground", hex(foreground));
            set(
                "messageActionHover",
                with_alpha(mix(chosen, away, 0.12), alpha),
            );
        }
        "messageSurface" => {
            set(role, value);
            set("messageForeground", text_on(on_canvas));
        }
        "searchMatchBackground" => {
            set(role, hex(on_canvas));
            set("searchMatchForeground", text_on(on_canvas));
        }
        "searchMatchActiveBackground" => {
            set(role, hex(on_canvas));
            set("searchMatchActiveForeground", text_on(on_canvas));
        }
        "codeBackground" => {
            set(role, value);
            set("codeForeground", text_on(on_canvas));
        }
        "sidebar" => {
            set(role, value);
            set("sidebarForeground", text_on(on_canvas));
        }
        "sidebarRowSelected" => {
            let selected = over(sidebar);
            set("sidebarRowHover", hex(mix(sidebar, selected, 0.5)));
            set("sidebarRowActive", hex(mix(sidebar, selected, 0.8)));
        }
        "terminalBackground" => {
            let foreground = readable_foreground(on_canvas);
            let night = is_dark(on_canvas);
            set(role, value);
            set("terminalForeground", hex(foreground));
            set(
                "terminalSelection",
                hex(mix(on_canvas, accent, if night { 0.35 } else { 0.18 })),
            );
            let bar = |amount| hex(mix(on_canvas, foreground, amount));
            set("terminalScrollbar", bar(if night { 0.42 } else { 0.22 }));
            set(
                "terminalScrollbarHover",
                bar(if night { 0.55 } else { 0.32 }),
            );
        }
        "error" | "warning" => {
            let surface = mix(canvas, on_canvas, if is_dark(canvas) { 0.16 } else { 0.08 });
            set(&format!("{role}Foreground"), tone_on(surface));
            set(&format!("{role}Surface"), hex(surface));
            set(role, value);
        }
        _ if same.is_empty() => set(role, value),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_literals_normalize_to_hex() {
        for (input, want) in [
            ("#ABC", "#aabbcc"),
            ("#aabbcc80", "#aabbcc80"),
            ("#aabbccff", "#aabbcc"),
            (" rgb(255, 0, 0) ", "#ff0000"),
            ("rgba(0 0 0 / 50%)", "#00000080"),
            ("hsl(120 100% 25%)", "#008000"),
            ("oklch(1 0 0)", "#ffffff"),
            ("oklab(0 0 0)", "#000000"),
            ("transparent", "#00000000"),
        ] {
            assert_eq!(normalize_color(input).as_deref(), Some(want), "{input}");
        }
        for bad in [
            "",
            "#12",
            "#gggggg",
            "red",
            "url(x)",
            "var(--a)",
            "rgb(1,2)",
            "oklch(a b c)",
        ] {
            assert_eq!(normalize_color(bad), None, "{bad}");
        }
    }

    #[test]
    fn vivid_palette_reads_on_its_surfaces() {
        for (dark, canvas, accent) in [(true, "#002b36", "#268bd2"), (false, "#ffffff", "#c2410c")]
        {
            let colors = vivid_theme_colors(dark, canvas, accent);
            let ratio =
                |a: &str, b: &str| contrast(rgb_of(&colors[a], BLACK), rgb_of(&colors[b], BLACK));
            assert_eq!(colors.len(), default_theme_colors(dark).len());
            assert!(ratio("text", "canvas") >= 4.5);
            assert!(ratio("sidebarForeground", "sidebar") >= 4.5);
            assert!(ratio("messageForeground", "messageSurface") >= 4.5);
        }
    }

    #[test]
    fn picking_a_surface_keeps_its_text_readable() {
        let mut colors = default_theme_colors(true);
        for role in [
            "canvas",
            "accent",
            "messageAction",
            "messageSurface",
            "codeBackground",
            "sidebar",
            "terminalBackground",
        ] {
            update_theme_color(&mut colors, true, role, "#f5f5f5");
        }
        let reads = |a: &str, b: &str| {
            contrast(rgb_of(&colors[a], BLACK), rgb_of(&colors[b], BLACK)) >= 4.5
        };
        assert_eq!(colors["chrome"], "#f5f5f5");
        assert_eq!(colors["focus"], "#f5f5f5");
        assert!(reads("accent", "accentForeground"));
        assert!(reads("messageAction", "messageActionForeground"));
        assert!(reads("messageSurface", "messageForeground"));
        assert!(reads("codeBackground", "codeForeground"));
        assert!(reads("sidebar", "sidebarForeground"));
        assert!(reads("terminalBackground", "terminalForeground"));
        update_theme_color(&mut colors, true, "diffAdded", "#00ff0080");
        assert_eq!(colors["diffAdded"], "#00ff0080");
        let before = colors.clone();
        update_theme_color(&mut colors, true, "canvas", "not a colour");
        assert_eq!(colors, before);
    }
}
