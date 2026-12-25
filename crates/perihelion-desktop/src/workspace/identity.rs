//! What tells projects and agents apart at a glance: a two-letter tile for
//! each project and the brand mark of each provider.

use std::sync::{Arc, OnceLock};

use gpui_kit::{Hsla, Image, ImageFormat, rgb, svg};
use perihelion_engine::ProjectIcon;

use super::*;

/// Tile colours as `(dark theme, light theme)`: gray, red, orange, amber,
/// yellow, lime, green, emerald, teal, cyan, sky, blue, indigo, violet,
/// purple, fuchsia, pink, rose.
const TILE_COLORS: [(u32, u32); 18] = [
    (0x99a1af, 0x4a5565),
    (0xff6467, 0xe7000b),
    (0xff8904, 0xf54900),
    (0xffba00, 0xe17100),
    (0xfcc800, 0xd08700),
    (0x9ae600, 0x5ea500),
    (0x05df72, 0x00a63e),
    (0x00d492, 0x009966),
    (0x00d5be, 0x009689),
    (0x00d3f2, 0x0092b8),
    (0x00bcff, 0x0084d1),
    (0x51a2ff, 0x155dfc),
    (0x7c86ff, 0x4f39f6),
    (0xa684ff, 0x7f22fe),
    (0xc27aff, 0x9810fa),
    (0xed6aff, 0xc800de),
    (0xfb64b6, 0xe60076),
    (0xff637e, 0xec003f),
];

/// Two uppercase letters for a project: the first letter, then a digit of the
/// first word, else the first letter of the last word, else the last letter.
///
/// shortcut: letters are `char`s, so a script that stacks several into one
/// glyph gets a partial glyph; segment graphemes when such a name shows up.
pub(super) fn monogram(name: &str) -> String {
    let words: Vec<Vec<char>> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| word.chars().collect())
        .collect();
    let Some(first_word) = words.first() else {
        return "PR".to_owned();
    };
    let second = first_word[1..]
        .iter()
        .find(|c| c.is_numeric())
        .or_else(|| match words.last() {
            Some(last) if words.len() > 1 => last.first(),
            _ => first_word.last(),
        })
        .unwrap_or(&first_word[0]);
    [first_word[0], *second]
        .iter()
        .filter_map(|c| c.to_uppercase().next())
        .collect()
}

fn tile_color(name: &str, dark: bool) -> Hsla {
    let name = name.trim().to_lowercase();
    let seed = if name.is_empty() { "project" } else { &name };
    let ix = seed
        .chars()
        .fold(0usize, |ix, c| (ix * 31 + c as usize) % TILE_COLORS.len());
    swatch(ix, dark)
}

/// The tile colour at `ix`, which wraps around.
pub(super) fn swatch(ix: usize, dark: bool) -> Hsla {
    let (on_dark, on_light) = TILE_COLORS[ix % TILE_COLORS.len()];
    rgb(if dark { on_dark } else { on_light }).into()
}

/// The rounded tile that stands for a project: its chosen icon, else a
/// monogram of its name.
pub(crate) fn project_tile(
    name: &str,
    icon: Option<&ProjectIcon>,
    size: f32,
    cx: &App,
) -> gpui_kit::Div {
    let tile = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(size / 4.))
        .overflow_hidden()
        .line_height(px(size));
    let (letters, color) = match icon {
        Some(ProjectIcon::Image(path)) => {
            return tile.child(img(path.clone()).size_full().rounded(px(size / 4.)));
        }
        Some(ProjectIcon::Emoji(emoji)) => {
            return tile.text_size(px(size * 0.75)).child(emoji.clone());
        }
        Some(ProjectIcon::Monogram { letters, color }) => (letters.clone(), *color),
        None => (monogram(name), None),
    };
    let dark = cx.theme().is_dark();
    let color = color.map_or_else(
        || tile_color(name, dark),
        |ix| swatch(usize::from(ix), dark),
    );
    tile.bg(color.opacity(0.14))
        .text_color(color)
        .font_family(cx.theme().mono_font_family.clone())
        .font_bold()
        .text_size(px(size * 0.56))
        .child(letters)
}

fn antigravity() -> Arc<Image> {
    static MARK: OnceLock<Arc<Image>> = OnceLock::new();
    MARK.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Png,
            include_bytes!("../../assets/providers/antigravity.png").to_vec(),
        ))
    })
    .clone()
}

/// The brand mark of `provider`, or the mark of the agent protocol for one
/// Perihelion has no picture of. `ink` colours the marks that have no colour.
pub(crate) fn provider_mark(provider: &str, size: f32, ink: Hsla) -> AnyElement {
    if provider == "antigravity" {
        return img(antigravity())
            .size(px(size))
            .flex_none()
            .into_any_element();
    }
    macro_rules! mark {
        ($file:literal) => {
            include_bytes!(concat!("../../assets/providers/", $file)).as_slice()
        };
    }
    let (data, color): (&[u8], Hsla) = match provider {
        "claude-code" => (mark!("claude.svg"), rgb(0xd97757).into()),
        "codex" => (mark!("openai.svg"), ink),
        "gemini" => (mark!("gemini.svg"), rgb(0x4893fc).into()),
        "opencode" => (mark!("opencode.svg"), ink),
        "cursor" => (mark!("cursor.svg"), ink),
        "kiro" => (mark!("kiro.svg"), rgb(0x9046ff).into()),
        "fx" => (mark!("fx.svg"), ink),
        "pi" => (mark!("pi.svg"), ink),
        _ => (mark!("acp.svg"), ink),
    };
    svg()
        .data(data)
        .size(px(size))
        .flex_none()
        .text_color(color)
        .into_any_element()
}

/// The colour the user gave the account of `scope`, `provider@account`.
pub(crate) fn account_accent(settings: &AppSettings, scope: &str) -> Option<Hsla> {
    gpui_kit::component::Colorize::parse_hex(settings.account_colors.get(scope)?).ok()
}

/// `mark` with the dot of its account's colour, ringed in `ground`.
pub(crate) fn with_accent(mark: AnyElement, accent: Option<Hsla>, ground: Hsla) -> AnyElement {
    let Some(accent) = accent else { return mark };
    div()
        .relative()
        .flex_none()
        .child(mark)
        .child(
            div()
                .absolute()
                .right(px(-2.))
                .bottom(px(-2.))
                .size(px(7.))
                .rounded_full()
                .bg(accent)
                .border_1()
                .border_color(ground),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monograms_tell_similar_projects_apart() {
        for (name, expected) in [
            ("harbor", "HR"),
            ("harbor-api", "HA"),
            ("t3code", "T3"),
            ("my cool app", "MA"),
            ("x", "XX"),
            ("élan", "ÉN"),
            ("  --  ", "PR"),
            ("", "PR"),
        ] {
            assert_eq!(monogram(name), expected, "{name:?}");
        }
    }

    #[test]
    fn a_project_keeps_its_color_whatever_the_case() {
        assert_eq!(tile_color("Harbor", true), tile_color(" harbor ", true));
        assert_ne!(tile_color("harbor", true), tile_color("harbor", false));
    }
}
