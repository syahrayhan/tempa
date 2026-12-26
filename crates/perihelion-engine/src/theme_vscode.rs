//! VS Code theme JSON to a Perihelion theme, after T3 Code's `vscodeThemeImport.ts`.

use serde_json::{Map, Value};

use crate::theme_color::{
    BLACK, Rgb, ThemeColors, WHITE, contrast, hex, hex_channels, is_dark, mix, readable_on, rgb_of,
    vivid_theme_colors,
};
use crate::theme_file::{CustomTheme, SyntaxStyle, ThemeSyntax, theme_id_from_name};
use crate::theme_palettes::{STANDARD_DARK, STANDARD_LIGHT};

/// Token types and the TextMate scopes that stand for them, tried in order.
const SYNTAX_SCOPES: &[(&str, &[&str])] = &[
    ("comment", &["comment"]),
    ("string", &["string"]),
    ("string.escape", &["constant.character.escape"]),
    ("string.regex", &["string.regexp"]),
    ("number", &["constant.numeric"]),
    (
        "boolean",
        &["constant.language.boolean", "constant.language"],
    ),
    ("constant", &["variable.other.constant", "constant"]),
    ("keyword", &["keyword.control", "keyword", "storage"]),
    ("keyword.declaration", &["storage.type", "storage"]),
    ("keyword.import", &["keyword.control.import"]),
    ("operator", &["keyword.operator"]),
    ("function", &["entity.name.function", "support.function"]),
    (
        "type",
        &["entity.name.type", "entity.name.class", "support.type"],
    ),
    ("variable", &["variable.other.readwrite", "variable"]),
    ("variable.parameter", &["variable.parameter"]),
    ("variable.special", &["variable.language"]),
    (
        "property",
        &["variable.other.property", "support.type.property-name"],
    ),
    ("punctuation", &["punctuation"]),
    ("tag", &["entity.name.tag"]),
    ("attribute", &["entity.other.attribute-name"]),
    ("namespace", &["entity.name.namespace"]),
    ("title", &["markup.heading"]),
    ("emphasis", &["markup.italic"]),
    ("emphasis.strong", &["markup.bold"]),
    ("link_uri", &["markup.underline.link"]),
    ("text.literal", &["markup.inline.raw"]),
    ("diff.plus", &["markup.inserted"]),
    ("diff.minus", &["markup.deleted"]),
];

pub(crate) fn is_vscode_theme(value: &Value) -> bool {
    if value.get("version").and_then(Value::as_u64) == Some(1) {
        return false;
    }
    value
        .get("colors")
        .and_then(Value::as_object)
        .is_some_and(|colors| colors.keys().any(|key| key.contains('.')))
        || value.get("tokenColors").is_some_and(Value::is_array)
}

#[derive(Clone, Copy)]
struct Rgba {
    rgb: Rgb,
    a: f64,
}

/// Hex or `color(srgb|display-p3 …)`, the forms VS Code themes use.
fn parse_color(value: Option<&Value>) -> Option<Rgba> {
    let text = value?.as_str()?.trim();
    if text.len() > 100 {
        return None;
    }
    if text.starts_with("color(") {
        return parse_color_function(&text.to_ascii_lowercase());
    }
    let (rgb, a) = hex_channels(text.strip_prefix('#').unwrap_or(text))?;
    Some(Rgba { rgb, a })
}

fn parse_color_function(text: &str) -> Option<Rgba> {
    let body = text.strip_prefix("color(")?.strip_suffix(')')?;
    let (space, rest) = body.trim().split_once(char::is_whitespace)?;
    if !matches!(space, "srgb" | "display-p3") {
        return None;
    }
    let number = |part: &str| -> Option<f64> {
        let value = match part.strip_suffix('%') {
            Some(percent) => percent.parse::<f64>().ok()? / 100.,
            None => part.parse().ok()?,
        };
        value.is_finite().then_some(value)
    };
    let (channels, alpha) = match rest.split_once('/') {
        Some((channels, alpha)) => (channels, number(alpha.trim())?),
        None => (rest, 1.),
    };
    let channels: Vec<f64> = channels
        .split_whitespace()
        .map(number)
        .collect::<Option<_>>()?;
    let [r, g, b] = channels[..] else {
        return None;
    };
    let decode = |v: f64| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let encode = |v: f64| {
        let v = v.clamp(0., 1.);
        if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1. / 2.4) - 0.055
        }
    };
    let [r, g, b] = if space == "srgb" {
        [r, g, b]
    } else {
        let (r, g, b) = (decode(r), decode(g), decode(b));
        [
            1.224_940_176_280_5 * r - 0.224_940_176_280_5 * g,
            -0.042_056_961_239 * r + 1.042_056_961_239 * g,
            -0.019_637_554_764_3 * r - 0.078_636_065_501_2 * g + 1.098_273_620_265_6 * b,
        ]
        .map(encode)
    };
    Some(Rgba {
        rgb: Rgb {
            r: r * 255.,
            g: g * 255.,
            b: b * 255.,
        },
        a: alpha.clamp(0., 1.),
    })
}

/// A translucent overlay composited onto the surface below it.
fn flatten(color: Rgba, base: Rgb) -> String {
    if color.a >= 1. {
        hex(color.rgb)
    } else {
        hex(mix(base, color.rgb, color.a))
    }
}

fn rgb(value: &str) -> Rgb {
    rgb_of(value, BLACK)
}

fn stands_apart(a: &str, b: &str) -> bool {
    contrast(rgb(a), rgb(b)) >= 1.1
}

struct Source<'a>(&'a Map<String, Value>);

impl Source<'_> {
    fn pick(&self, keys: &[&str]) -> Option<Rgba> {
        keys.iter().find_map(|key| parse_color(self.0.get(*key)))
    }

    fn solid_over(&self, base: Rgb, keys: &[&str]) -> Option<String> {
        self.pick(keys).map(|color| flatten(color, base))
    }

    /// The theme's colour when it reads on `surface`, else `fallback`, else
    /// black or white.
    fn readable(&self, surface: &str, fallback: &str, keys: &[&str]) -> String {
        let surface_rgb = rgb(surface);
        let reads = |candidate: &str| contrast(rgb(candidate), surface_rgb) >= 4.5;
        match self.solid_over(surface_rgb, keys) {
            Some(color) if reads(&color) => color,
            _ if reads(fallback) => fallback.to_owned(),
            _ if is_dark(surface_rgb) => "#ffffff".into(),
            _ => "#000000".into(),
        }
    }
}

pub(crate) fn humanize(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains(char::is_whitespace) || !trimmed.contains(['-', '_', '.']) {
        return trimmed.to_owned();
    }
    trimmed
        .split(['-', '_', '.'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn name_of(value: &Value) -> String {
    ["displayName", "name"]
        .iter()
        .filter_map(|key| value.get(*key).and_then(Value::as_str))
        .map(|name| humanize(name).chars().take(48).collect::<String>())
        .map(|name| name.trim().to_owned())
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "VS Code theme".to_owned())
}

pub(crate) fn parse(value: &Value) -> Result<CustomTheme, String> {
    let empty = Map::new();
    let source = Source(
        value
            .get("colors")
            .and_then(Value::as_object)
            .unwrap_or(&empty),
    );
    let canvas_color = source
        .pick(&["editor.background", "editorPane.background"])
        .ok_or("That VS Code theme has no \"editor.background\" color, so there is nothing to build a palette from. A file it includes is not read.")?;
    let canvas = canvas_color.rgb;
    let canvas_hex = hex(canvas);
    let dark = match value
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_lowercase)
        .as_deref()
    {
        Some("light" | "hc-light") => false,
        Some("dark" | "hc-black") => true,
        _ => is_dark(canvas),
    };

    let standard = |role: &str| {
        let table = if dark { STANDARD_DARK } else { STANDARD_LIGHT };
        table
            .iter()
            .find(|(name, _)| *name == role)
            .map_or_else(String::new, |(_, value)| hex(rgb(value)))
    };
    let raised_candidate =
        source.solid_over(canvas, &["editorWidget.background", "dropdown.background"]);
    let visible = |candidate: &str| {
        stands_apart(candidate, &canvas_hex)
            && raised_candidate
                .as_deref()
                .is_none_or(|raised| stands_apart(candidate, raised))
    };
    let accent = [
        "focusBorder",
        "button.background",
        "textLink.foreground",
        "activityBarBadge.background",
        "progressBar.background",
        "badge.background",
    ]
    .iter()
    .filter_map(|key| parse_color(source.0.get(*key)))
    .find(|color| visible(&flatten(*color, canvas)));
    let (accent, accent_hex) = match accent {
        Some(color) => (color, flatten(color, canvas)),
        None => {
            let fallback = standard("accent");
            let chosen = [fallback.clone(), "#ffffff".into(), "#000000".into()]
                .into_iter()
                .find(|candidate| visible(candidate))
                .unwrap_or(fallback);
            (
                Rgba {
                    rgb: rgb(&chosen),
                    a: 1.,
                },
                chosen,
            )
        }
    };

    let muted_accent = flatten(
        Rgba {
            rgb: accent.rgb,
            a: 0.2,
        },
        canvas,
    );
    let derived: ThemeColors = vivid_theme_colors(dark, &canvas_hex, &muted_accent);
    let from = |role: &str| derived.get(role).cloned().unwrap_or_default();
    let or = |base: Rgb, keys: &[&str], role: &str| {
        source.solid_over(base, keys).unwrap_or_else(|| from(role))
    };

    let sidebar_hex = or(
        canvas,
        &["sideBar.background", "activityBar.background"],
        "sidebar",
    );
    let sidebar = rgb(&sidebar_hex);
    let terminal_hex = or(
        canvas,
        &["terminal.background", "panel.background"],
        "terminalBackground",
    );
    let terminal = rgb(&terminal_hex);

    // Status colours also fill controls, so a dim one is lightened along its
    // hue; one hidden in the canvas has no hue to keep.
    let status = |role: &str, keys: &[&str]| {
        let base = source
            .solid_over(canvas, keys)
            .filter(|color| stands_apart(color, &canvas_hex))
            .unwrap_or_else(|| from(role));
        readable_on(&base, canvas, 4.5)
    };

    let raised = raised_candidate
        .clone()
        .unwrap_or_else(|| from("surfaceRaised"));
    let button = source.solid_over(canvas, &["button.background"]);
    let action = button
        .clone()
        .filter(|b| stands_apart(b, &canvas_hex) && stands_apart(b, &raised))
        .unwrap_or_else(|| accent_hex.clone());
    let clear_of_action = |c: &str| stands_apart(c, &canvas_hex) && stands_apart(c, &action);
    let input = ["input.background", "input.border"]
        .iter()
        .filter_map(|key| source.solid_over(canvas, &[key]))
        .find(|c| clear_of_action(c))
        .or_else(|| {
            [
                from("input"),
                from("surfaceRaised"),
                standard("input"),
                "#000000".into(),
                "#ffffff".into(),
                "#808080".into(),
            ]
            .into_iter()
            .find(|c| clear_of_action(c))
        })
        .unwrap_or_else(|| "#808080".into());
    let search = or(
        canvas,
        &["editor.findMatchHighlightBackground"],
        "searchMatchBackground",
    );
    let search_active = or(
        canvas,
        &["editor.findMatchBackground"],
        "searchMatchActiveBackground",
    );

    let mut colors = derived.clone();
    let mut set = |role: &str, value: String| {
        colors.insert(role.to_owned(), value);
    };
    set("canvas", canvas_hex.clone());
    set(
        "text",
        source.readable(
            &canvas_hex,
            &from("text"),
            &["editor.foreground", "foreground"],
        ),
    );
    set(
        "textMuted",
        source.readable(
            &canvas_hex,
            &from("textMuted"),
            &["descriptionForeground", "disabledForeground"],
        ),
    );
    set(
        "surface",
        or(canvas, &["editorWidget.background"], "surface"),
    );
    set("surfaceRaised", raised.clone());
    set(
        "surfaceOverlay",
        or(
            canvas,
            &[
                "menu.background",
                "quickInput.background",
                "dropdown.background",
            ],
            "surfaceOverlay",
        ),
    );
    set(
        "border",
        or(
            canvas,
            &["panel.border", "editorGroup.border", "contrastBorder"],
            "border",
        ),
    );
    set("input", input);
    set(
        "placeholder",
        source.readable(
            &raised,
            &from("placeholder"),
            &["input.placeholderForeground"],
        ),
    );
    set(
        "error",
        status("error", &["editorError.foreground", "errorForeground"]),
    );
    set("warning", status("warning", &["editorWarning.foreground"]));
    set(
        "accentSurface",
        or(
            canvas,
            &["list.activeSelectionBackground", "list.hoverBackground"],
            "accentSurface",
        ),
    );
    set(
        "codeBackground",
        or(canvas, &["textCodeBlock.background"], "codeBackground"),
    );
    set(
        "searchMatchForeground",
        source.readable(
            &search,
            &from("searchMatchForeground"),
            &[
                "editor.findMatchHighlightForeground",
                "editor.foreground",
                "foreground",
            ],
        ),
    );
    set("searchMatchBackground", search);
    set(
        "searchMatchActiveForeground",
        source.readable(
            &search_active,
            &from("searchMatchActiveForeground"),
            &[
                "editor.findMatchForeground",
                "editor.foreground",
                "foreground",
            ],
        ),
    );
    set("searchMatchActiveBackground", search_active);
    set(
        "sidebarForeground",
        source.readable(
            &sidebar_hex,
            &from("sidebarForeground"),
            &["sideBar.foreground"],
        ),
    );
    set("sidebar", sidebar_hex);
    set(
        "sidebarBorder",
        or(sidebar, &["sideBar.border"], "sidebarBorder"),
    );
    set(
        "sidebarRowHover",
        or(sidebar, &["list.hoverBackground"], "sidebarRowHover"),
    );
    set(
        "sidebarRowActive",
        or(
            sidebar,
            &["list.inactiveSelectionBackground", "list.hoverBackground"],
            "sidebarRowActive",
        ),
    );
    set(
        "sidebarRowSelected",
        or(
            sidebar,
            &["list.activeSelectionBackground"],
            "sidebarRowSelected",
        ),
    );
    set(
        "terminalForeground",
        source.readable(
            &terminal_hex,
            &from("terminalForeground"),
            &["terminal.foreground"],
        ),
    );
    set("terminalBackground", terminal_hex);
    set(
        "terminalCursor",
        or(
            terminal,
            &["terminalCursor.foreground", "editorCursor.foreground"],
            "terminalCursor",
        ),
    );
    set(
        "terminalSelection",
        or(
            terminal,
            &["terminal.selectionBackground", "editor.selectionBackground"],
            "terminalSelection",
        ),
    );
    set(
        "terminalScrollbar",
        or(
            terminal,
            &["scrollbarSlider.background"],
            "terminalScrollbar",
        ),
    );
    set("accent", accent_hex.clone());
    set("focus", accent_hex.clone());
    set("messageAction", action.clone());
    let action_text = source.readable(
        &action,
        &from("messageActionForeground"),
        &["button.foreground"],
    );
    set("messageActionForeground", action_text.clone());
    let reads = |candidate: &str| contrast(rgb(&action_text), rgb(candidate)) >= 4.5;
    let hover = (button.as_deref() == Some(action.as_str()))
        .then(|| source.solid_over(canvas, &["button.hoverBackground"]))
        .flatten()
        .filter(|h| stands_apart(h, &canvas_hex) && stands_apart(h, &raised) && reads(h))
        .unwrap_or_else(|| {
            // Shading away from the label only adds contrast.
            let shades = if crate::theme_color::luminance(rgb(&action_text))
                > crate::theme_color::luminance(rgb(&action))
            {
                [BLACK, WHITE]
            } else {
                [WHITE, BLACK]
            };
            shades
                .iter()
                .map(|&shade| hex(mix(rgb(&action), shade, 0.12)))
                .find(|candidate| *candidate != action && reads(candidate))
                .unwrap_or_else(|| action.clone())
        });
    set("messageActionHover", hover);
    set(
        "accentForeground",
        source.readable(
            &accent_hex,
            &from("accentForeground"),
            &["button.foreground"],
        ),
    );

    let name = name_of(value);
    let foreground = source.solid_over(canvas, &["editor.foreground", "foreground"]);
    let syntax = token_colors(value.get("tokenColors"), canvas, foreground);
    let mut theme = CustomTheme {
        id: theme_id_from_name(&name),
        name,
        ..Default::default()
    };
    if dark {
        theme.dark = Some(colors);
        theme.dark_syntax = syntax;
    } else {
        theme.light = Some(colors);
        theme.light_syntax = syntax;
    }
    Ok(theme)
}

fn token_colors(value: Option<&Value>, canvas: Rgb, foreground: Option<String>) -> ThemeSyntax {
    let Some(rules) = value.and_then(Value::as_array) else {
        return ThemeSyntax::new();
    };
    // Tokens here carry no parent scopes, so descendant and exclusion
    // selectors never match.
    let rules: Vec<(Vec<&str>, &Map<String, Value>)> = rules
        .iter()
        .take(4000)
        .filter_map(|rule| {
            let settings = rule.get("settings")?.as_object()?;
            let scopes: Vec<&str> = match rule.get("scope") {
                Some(Value::String(scope)) => scope.split(',').collect(),
                Some(Value::Array(scopes)) => scopes.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            };
            let selectors = scopes
                .into_iter()
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty()
                        && s.chars()
                            .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
                })
                .collect();
            Some((selectors, settings))
        })
        .collect();
    // TextMate precedence: the longest matching selector wins, then the later rule.
    let lookup = |scope: &str, key: &str| {
        let mut found = None;
        let mut depth = 0;
        for (selectors, settings) in &rules {
            let Some(value) = settings.get(key) else {
                continue;
            };
            for selector in selectors {
                let matches = scope
                    .strip_prefix(selector)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'));
                let parts = selector.split('.').count();
                if matches && parts >= depth {
                    depth = parts;
                    found = Some(value);
                }
            }
        }
        found
    };
    let mut syntax = ThemeSyntax::new();
    for (token, scopes) in SYNTAX_SCOPES {
        for scope in *scopes {
            let color = parse_color(lookup(scope, "foreground"));
            let font = lookup(scope, "fontStyle").and_then(Value::as_str);
            let words: Vec<&str> = font
                .map(|f| f.split_whitespace().collect())
                .unwrap_or_default();
            let mut style = SyntaxStyle {
                color: color.map(|c| flatten(c, canvas)),
                ..Default::default()
            };
            if font == Some("") {
                style.font_style = Some("normal".into());
                style.font_weight = Some(400);
            }
            if words.contains(&"italic") {
                style.font_style = Some("italic".into());
            }
            if words.contains(&"bold") {
                style.font_weight = Some(700);
            }
            if style != SyntaxStyle::default() {
                syntax.insert((*token).to_owned(), style);
                break;
            }
        }
    }
    // Unscoped code takes the editor's text colour, as in VS Code.
    if !syntax.is_empty()
        && let Some(color) = foreground
    {
        syntax.insert(
            "foreground".into(),
            SyntaxStyle {
                color: Some(color),
                ..Default::default()
            },
        );
    }
    syntax
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme_file::parse_theme_import;

    fn theme(source: &str) -> CustomTheme {
        parse_theme_import(source).unwrap().theme
    }

    #[test]
    fn vscode_jsonc_imports_and_takes_its_appearance_from_the_background() {
        for source in [
            "{ // line comment\n \"name\": \"Test\", \"colors\": { \"editor.background\": \"#002b36\" } }",
            r##"{ "name": "Test", "colors": { "editor.background": "#002b36", }, "tokenColors": [ { "scope": ["comment",], "settings": {}, }, ], }"##,
        ] {
            let theme = theme(source);
            assert_eq!(theme.name, "Test");
            assert_eq!(theme.dark.unwrap()["canvas"], "#002b36");
        }
        let light = theme(r##"{"name":"a-b","colors":{"editor.background":"#fdfdfd"}}"##);
        assert_eq!((light.name.as_str(), light.dark), ("A B", None));
    }

    #[test]
    fn a_button_hover_the_label_cannot_be_read_on_is_replaced() {
        let theme = theme(
            r##"{"name":"Light","type":"light","colors":{"editor.background":"#ffffff",
                "button.background":"#007acc","button.foreground":"#ffffff",
                "button.hoverBackground":"#b8b5df"}}"##,
        );
        assert_eq!(theme.light.unwrap()["messageActionHover"], "#006bb4");
    }

    #[test]
    fn syntax_colours_follow_textmate_precedence() {
        let theme = theme(
            r##"{"type":"dark",
            "colors":{"editor.background":"#101820","editor.foreground":"#aabbcc"},
            "tokenColors":[
              {"scope":"keyword","settings":{"foreground":"#ff00ff"}},
              {"scope":"keyword.control","settings":{"foreground":"#ff0000"}},
              {"scope":["string","source.ts comment"],"settings":{"foreground":"#00ff00"}},
              {"scope":"comment","settings":{"foreground":"#ffff0080","fontStyle":"italic bold"}},
              {"scope":"markup.heading","settings":{"fontStyle":"bold"}},
              {"scope":"variable","settings":{"fontStyle":"italic bold"}},
              {"scope":"variable.parameter","settings":{"fontStyle":""}}]}"##,
        );
        let syntax = &theme.dark_syntax;
        let color = |token: &str| syntax[token].color.as_deref().unwrap();
        assert_eq!(color("keyword"), "#ff0000");
        assert_eq!(color("operator"), "#ff00ff");
        assert_eq!(color("string"), "#00ff00");
        assert_eq!(color("comment"), "#888c10");
        assert_eq!(syntax["comment"].font_weight, Some(700));
        assert_eq!(color("foreground"), "#aabbcc");
        assert_eq!(syntax["title"].color, None);
        assert_eq!(
            syntax["variable.parameter"].font_style.as_deref(),
            Some("normal")
        );
        // Exported and read back, the syntax is the same.
        assert_eq!(
            parse_theme_import(&theme.export())
                .unwrap()
                .theme
                .dark_syntax,
            theme.dark_syntax
        );
    }
}
