//! Custom themes: T3 Code's theme file format (read and written), where the
//! themes are kept, and the background image. Imported text is untrusted: it is
//! size-capped, colours are parsed strictly and no path in it is ever read.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::theme_color::{ThemeColors, default_theme_colors, normalize_color, vivid_theme_colors};
use crate::theme_palettes::THEME_COLOR_ROLES;
use crate::{Engine, Error, Result};

/// Theme files are a few KB; anything bigger is not read.
pub const THEME_FILE_MAX_BYTES: usize = 256 * 1024;
/// T3's cap on a background image.
pub const BACKGROUND_MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Colours Perihelion paints that T3 has no role for, kept under `perihelion` in a file.
pub const PERIHELION_THEME_ROLES: [&str; 3] = ["diffAdded", "diffRemoved", "fileIcon"];

const THEMES_KEY: &str = "custom_themes";
const NAME_MAX: usize = 48;
const RESERVED_IDS: [&str; 13] = [
    "system",
    "light",
    "dark",
    "t3-chat",
    "grove",
    "ocean",
    "ember",
    "iris",
    "t3-chat-dark",
    "t3-grove",
    "t3-ocean",
    "t3-ember",
    "t3-iris",
];

/// One token's code style.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyntaxStyle {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// `italic` or `normal`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_style: Option<String>,
    /// 400 or 700.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_weight: Option<u16>,
}

/// Code colours by token type, such as `keyword`.
pub type ThemeSyntax = BTreeMap<String, SyntaxStyle>;

/// A theme the user made or imported: a palette for light, dark or both.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomTheme {
    pub id: String,
    pub name: String,
    pub light: Option<ThemeColors>,
    pub dark: Option<ThemeColors>,
    pub light_syntax: ThemeSyntax,
    pub dark_syntax: ThemeSyntax,
    /// The Open VSX extension it was installed from, `open-vsx:namespace.name`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
}

impl CustomTheme {
    pub fn colors(&self, dark: bool) -> Option<&ThemeColors> {
        if dark {
            self.dark.as_ref()
        } else {
            self.light.as_ref()
        }
    }

    pub fn syntax(&self, dark: bool) -> &ThemeSyntax {
        if dark {
            &self.dark_syntax
        } else {
            &self.light_syntax
        }
    }

    /// The theme as a JSON file that T3 Code imports.
    pub fn export(&self) -> String {
        let base_dark = self.light.is_none();
        let t3 = |colors: &ThemeColors| {
            colors
                .iter()
                .filter(|(role, _)| THEME_COLOR_ROLES.contains(&role.as_str()))
                .map(|(role, value)| (role.clone(), Value::from(value.clone())))
                .collect::<Map<_, _>>()
        };
        let appearance = |dark| if dark { "dark" } else { "light" };
        let mut file = Map::new();
        file.insert("version".into(), 1.into());
        file.insert("id".into(), theme_id_from_name(&self.name).into());
        file.insert("name".into(), self.name.clone().into());
        file.insert("appearance".into(), appearance(base_dark).into());
        let base = self.colors(base_dark).map(t3).unwrap_or_default();
        file.insert("colors".into(), base.into());
        if !base_dark && let Some(dark) = &self.dark {
            file.insert("variants".into(), serde_json::json!({ "dark": t3(dark) }));
        }
        let mut syntax = Map::new();
        let mut extras = Map::new();
        for dark in [false, true] {
            if !self.syntax(dark).is_empty() {
                syntax.insert(
                    appearance(dark).into(),
                    serde_json::to_value(self.syntax(dark)).unwrap_or_default(),
                );
            }
            let own: Map<_, _> = self
                .colors(dark)
                .into_iter()
                .flatten()
                .filter(|(role, _)| PERIHELION_THEME_ROLES.contains(&role.as_str()))
                .map(|(role, value)| (role.clone(), Value::from(value.clone())))
                .collect();
            if !own.is_empty() {
                extras.insert(appearance(dark).into(), own.into());
            }
        }
        if !syntax.is_empty() {
            file.insert("syntax".into(), syntax.into());
        }
        if !extras.is_empty() {
            file.insert("perihelion".into(), extras.into());
        }
        let mut text = serde_json::to_string_pretty(&Value::Object(file)).unwrap_or_default();
        text.push('\n');
        text
    }
}

/// An imported theme, and anything in the file that was left out.
#[derive(Debug)]
pub struct ImportedTheme {
    pub theme: CustomTheme,
    pub warning: Option<&'static str>,
}

/// The text of a picked theme file, read no further than the size cap.
pub fn read_theme_file(path: &Path) -> std::result::Result<String, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            // One byte past the cap, so `parse_theme_import` can tell.
            file.take(THEME_FILE_MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|error| format!("Couldn't read that file: {error}."))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Reads a T3 Code theme file or a VS Code theme (JSON with comments).
pub fn parse_theme_import(source: &str) -> std::result::Result<ImportedTheme, String> {
    if source.len() > THEME_FILE_MAX_BYTES {
        return Err(format!(
            "That theme is larger than {} KB, so it was not read.",
            THEME_FILE_MAX_BYTES / 1024
        ));
    }
    let source = source.trim_start_matches('\u{feff}');
    let relaxed: Value = serde_json::from_str(&strip_jsonc(source))
        .map_err(|_| "That theme file is not valid JSON.".to_owned())?;
    if crate::theme_vscode::is_vscode_theme(&relaxed) {
        return crate::theme_vscode::parse(&relaxed).map(|theme| ImportedTheme {
            theme,
            warning: relaxed
                .get("include")
                .is_some()
                .then_some("The file it includes was not read."),
        });
    }
    // T3's own format is strict JSON.
    let value: Value = serde_json::from_str(source)
        .map_err(|_| "That theme file is not valid JSON.".to_owned())?;
    let theme = parse_theme_file(&value)?;
    Ok(ImportedTheme {
        theme,
        warning: value
            .get("css")
            .is_some()
            .then_some("Its custom CSS was left out; Perihelion has no CSS."),
    })
}

fn parse_theme_file(value: &Value) -> std::result::Result<CustomTheme, String> {
    let file = value
        .as_object()
        .ok_or("Theme files must contain a JSON object.")?;
    if file.get("version").and_then(Value::as_u64) != Some(1) {
        return Err("This theme file uses an unsupported version. Expected 1.".into());
    }
    let name = file
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty() && name.chars().count() <= NAME_MAX)
        .ok_or("Theme files need a name (48 characters or fewer).")?;
    let dark = match file.get("appearance").and_then(Value::as_str) {
        Some("dark") => true,
        Some("light") => false,
        _ => return Err("Theme files need an appearance of \"light\" or \"dark\".".into()),
    };
    let overrides = color_overrides(
        file.get("colors")
            .ok_or("Theme files need a colors object.")?,
    )?;
    let fallback = match (file.get("canvas"), file.get("accent")) {
        (Some(canvas), Some(accent)) => {
            let seed = |label: &str, value: &Value| {
                value
                    .as_str()
                    .filter(|value| normalize_color(value).is_some())
                    .map(str::to_owned)
                    .ok_or(format!(
                        "The theme's \"{label}\" must be a literal CSS color."
                    ))
            };
            vivid_theme_colors(dark, &seed("canvas", canvas)?, &seed("accent", accent)?)
        }
        _ => default_theme_colors(dark),
    };
    let merged = |mut base: ThemeColors, over: ThemeColors| {
        base.extend(over);
        base
    };
    let mut light_colors = None;
    let mut dark_colors = None;
    *(if dark {
        &mut dark_colors
    } else {
        &mut light_colors
    }) = Some(merged(fallback, overrides));
    if let Some(variants) = file.get("variants") {
        let variants = variants
            .as_object()
            .ok_or("Theme variants must be an object.")?;
        for (appearance, colors) in variants {
            let variant_dark = match appearance.as_str() {
                "dark" => true,
                "light" => false,
                _ => return Err("Theme variants may only be named \"light\" or \"dark\".".into()),
            };
            if variant_dark == dark {
                return Err("Theme variants must not repeat the base appearance.".into());
            }
            let colors = merged(default_theme_colors(variant_dark), color_overrides(colors)?);
            *(if variant_dark {
                &mut dark_colors
            } else {
                &mut light_colors
            }) = Some(colors);
        }
    }
    // Perihelion's own colours, ignored when they are not colours.
    for (appearance, colors) in [("light", &mut light_colors), ("dark", &mut dark_colors)] {
        // `tempa` in files from when the app was called Tempa.
        let own = file
            .get("perihelion")
            .or_else(|| file.get("tempa"))
            .and_then(|own| own.get(appearance));
        if let Some(colors) = colors {
            for role in PERIHELION_THEME_ROLES {
                let value = own.and_then(|own| own.get(role)).and_then(Value::as_str);
                if let Some(value) = value.and_then(normalize_color) {
                    colors.insert(role.to_owned(), value);
                }
            }
        }
    }
    let syntax =
        |appearance: &str| parse_syntax(file.get("syntax").and_then(|s| s.get(appearance)));
    Ok(CustomTheme {
        id: theme_id_from_name(name),
        name: name.to_owned(),
        light_syntax: syntax("light"),
        dark_syntax: syntax("dark"),
        light: light_colors,
        dark: dark_colors,
        collection: None,
    })
}

fn color_overrides(value: &Value) -> std::result::Result<ThemeColors, String> {
    let object = value.as_object().ok_or("Theme colors must be objects.")?;
    let mut colors = ThemeColors::new();
    for (role, value) in object {
        // Only known roles reach a message, so a hostile key is never echoed.
        if !THEME_COLOR_ROLES.contains(&role.as_str()) {
            return Err("The file has a color role that themes do not support.".into());
        }
        let color = value.as_str().and_then(normalize_color).ok_or(format!(
            "The color for \"{role}\" must be a literal CSS color such as oklch(0.62 0.2 280)."
        ))?;
        colors.insert(role.clone(), color);
    }
    if colors.is_empty() {
        return Err("Add at least one color role to the theme file.".into());
    }
    Ok(colors)
}

fn parse_syntax(value: Option<&Value>) -> ThemeSyntax {
    let Some(styles) = value.and_then(Value::as_object) else {
        return ThemeSyntax::new();
    };
    styles
        .iter()
        .filter(|(token, _)| token.len() <= 40)
        .take(200)
        .filter_map(|(token, style)| {
            let parsed = SyntaxStyle {
                color: style
                    .get("color")
                    .and_then(Value::as_str)
                    .filter(|c| c.starts_with('#') && matches!(c.len(), 7 | 9))
                    .and_then(normalize_color),
                font_style: style
                    .get("font_style")
                    .and_then(Value::as_str)
                    .filter(|s| matches!(*s, "italic" | "normal"))
                    .map(str::to_owned),
                font_weight: style
                    .get("font_weight")
                    .and_then(Value::as_u64)
                    .filter(|w| matches!(w, 400 | 700))
                    .map(|w| w as u16),
            };
            (parsed != SyntaxStyle::default()).then(|| (token.clone(), parsed))
        })
        .collect()
}

/// Comments and trailing commas removed, as VS Code theme files allow them.
pub(crate) fn strip_jsonc(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                while chars.peek().is_some_and(|&c| c != '\n') {
                    chars.next();
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
                out.push(' ');
            }
            '}' | ']' => {
                let kept = out.trim_end().len();
                if out[..kept].ends_with(',') {
                    out.remove(kept - 1);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// The id a theme of this name gets, as T3 derives it.
pub fn theme_id_from_name(name: &str) -> String {
    let label = name.trim().to_lowercase();
    if label.is_empty() {
        return "custom-theme".into();
    }
    let slug: Vec<&str> = label
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect();
    let mut id: String = slug.join("-").chars().take(NAME_MAX).collect();
    // Names in other scripts would slug to nothing or to the same text.
    if id.is_empty() || label.chars().any(|c| c.is_alphanumeric() && c > '\u{24f}') {
        let hash = label.encode_utf16().fold(2_166_136_261u32, |hash, unit| {
            (hash ^ u32::from(unit)).wrapping_mul(16_777_619)
        });
        id = format!("theme-{hash:x}");
    }
    if RESERVED_IDS.contains(&id.as_str()) {
        id.push_str("-custom");
    }
    id
}

/// `name`, or `name 2`, `name 3`… so that its id is not one of `taken`.
pub fn unique_theme_name(name: &str, taken: &[CustomTheme]) -> (String, String) {
    let name = name.trim();
    let free = |candidate: &str| {
        let id = theme_id_from_name(candidate);
        (!taken.iter().any(|theme| theme.id == id)).then_some((candidate.to_owned(), id))
    };
    free(name)
        .or_else(|| {
            (2..10_000).find_map(|n| {
                let suffix = format!(" {n}");
                let stem: String = name.chars().take(NAME_MAX - suffix.len()).collect();
                free(&format!("{}{suffix}", stem.trim_end()))
            })
        })
        .unwrap_or_else(|| (name.to_owned(), theme_id_from_name(name)))
}

/// The image type of `bytes`, as a file extension.
fn image_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.get(..4) == Some(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("webp")
    } else {
        None
    }
}

impl Engine {
    /// The themes the user made or imported.
    pub fn custom_themes(&self) -> Result<Vec<CustomTheme>> {
        let raw = self.inner.store.get_setting(THEMES_KEY)?;
        match raw {
            None => Ok(Vec::new()),
            Some(raw) => serde_json::from_str(&raw)
                .map_err(|e| Error::Invalid(format!("stored custom themes are unreadable ({e})"))),
        }
    }

    pub fn save_custom_themes(&self, themes: &[CustomTheme]) -> Result<()> {
        let _write = self.settings_write();
        self.write_custom_themes(themes)
    }

    /// With `settings_write` held.
    pub(crate) fn write_custom_themes(&self, themes: &[CustomTheme]) -> Result<()> {
        self.keep_agent_themes(themes)?;
        let json = serde_json::to_string(themes)
            .map_err(|e| Error::Invalid(format!("serializing themes: {e}")))?;
        self.inner.store.set_setting(THEMES_KEY, &json)?;
        Ok(())
    }

    /// Adds `theme` under a name and id no other theme has, and returns it.
    pub fn add_custom_theme(&self, mut theme: CustomTheme) -> Result<CustomTheme> {
        let _write = self.settings_write();
        let mut themes = self.custom_themes()?;
        (theme.name, theme.id) = unique_theme_name(&theme.name, &themes);
        themes.push(theme.clone());
        self.write_custom_themes(&themes)?;
        Ok(theme)
    }

    /// Puts an extension's themes where its earlier ones were, replacing them,
    /// if those are still `expected`: what was there when its download began.
    pub fn install_theme_collection(
        &self,
        collection: &str,
        installed: Vec<CustomTheme>,
        expected: &[CustomTheme],
    ) -> Result<()> {
        let _write = self.settings_write();
        let mut themes = self.custom_themes()?;
        let ours = |theme: &CustomTheme| theme.collection.as_deref() == Some(collection);
        if !themes.iter().filter(|theme| ours(theme)).eq(expected) {
            return Err(Error::Invalid(
                "Your installed themes changed while this package was downloading. Try again."
                    .into(),
            ));
        }
        let at = themes.iter().position(ours).unwrap_or(themes.len());
        themes.retain(|theme| !ours(theme));
        themes.retain(|theme| !installed.iter().any(|new| new.id == theme.id));
        let at = at.min(themes.len());
        themes.splice(at..at, installed);
        self.write_custom_themes(&themes)
    }

    /// Where the background image of this name is.
    pub fn background_image_path(&self, name: &str) -> PathBuf {
        // Only a bare file name: the setting is not a path to read from.
        let name = Path::new(name).file_name().unwrap_or_default();
        self.inner.data_dir.join(name)
    }

    /// Copies a JPEG, PNG or WebP of at most 16 MB into the data folder and
    /// returns the name to keep in the settings. `decodes` sees the bytes
    /// about to be kept and says why they are not a picture that can be shown.
    /// Older images stay until [`Self::remove_background_images`], for the
    /// settings still name one. Reads and writes files, so call it off the UI
    /// thread.
    pub fn set_background_image(
        &self,
        source: &Path,
        decodes: impl FnOnce(&[u8]) -> std::result::Result<(), &'static str>,
    ) -> Result<String> {
        let file = std::fs::File::open(source)
            .map_err(|e| Error::io("opening the image".to_owned(), e))?;
        if !file.metadata().is_ok_and(|meta| meta.is_file()) {
            return Err(Error::Invalid("Choose an image file.".into()));
        }
        let mut bytes = Vec::new();
        file.take(BACKGROUND_MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Error::io("reading the image".to_owned(), e))?;
        if bytes.len() as u64 > BACKGROUND_MAX_BYTES {
            return Err(Error::Invalid(
                "That image is larger than 16 MB, the most a background may be.".into(),
            ));
        }
        let extension = image_extension(&bytes).ok_or(Error::Invalid(
            "A background must be a JPEG, PNG or WebP image.".into(),
        ))?;
        decodes(&bytes).map_err(|error| Error::Invalid(error.to_owned()))?;
        // A new name each time, so the old image is never shown from a cache.
        let name = format!("background-{}.{extension}", perihelion_core::now_ms());
        std::fs::write(self.background_image_path(&name), bytes)
            .map_err(|e| Error::io("saving the image".to_owned(), e))?;
        Ok(name)
    }

    /// Deletes the stored background images, keeping `keep`.
    pub fn remove_background_images(&self, keep: Option<&str>) {
        let Ok(entries) = std::fs::read_dir(&self.inner.data_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let ours = name.starts_with("background-")
                && [".jpg", ".png", ".webp"].iter().any(|e| name.ends_with(e));
            if ours && keep != Some(&*name) && std::fs::remove_file(entry.path()).is_err() {
                log::warn!("removing an old background image failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(body: &str) -> std::result::Result<ImportedTheme, String> {
        parse_theme_import(body)
    }

    #[test]
    fn a_theme_file_keeps_optional_light_and_dark_palettes() {
        let imported = file(
            r##"{"version":1,"id":"rosewood","name":"Rosewood","appearance":"light",
                "colors":{"canvas":"#f8fbff","text":"#10243d"},
                "variants":{"dark":{"canvas":"#101827"}},"css":"a{}"}"##,
        )
        .unwrap();
        assert!(imported.warning.is_some());
        let theme = imported.theme;
        assert_eq!(theme.light.as_ref().unwrap()["canvas"], "#f8fbff");
        assert_eq!(theme.dark.as_ref().unwrap()["canvas"], "#101827");
        // Missing roles take T3's default palette.
        assert_eq!(
            theme.dark.as_ref().unwrap()["accent"],
            default_theme_colors(true)["accent"]
        );
    }

    #[test]
    fn export_round_trips_and_keeps_perihelions_colours_apart() {
        let mut colors = default_theme_colors(true);
        colors.insert("diffAdded".into(), "#00ff00".into());
        let mut syntax = ThemeSyntax::new();
        syntax.insert(
            "keyword".into(),
            SyntaxStyle {
                color: Some("#ff0000".into()),
                font_style: Some("italic".into()),
                font_weight: Some(700),
            },
        );
        let theme = CustomTheme {
            id: "night".into(),
            name: "Night".into(),
            dark: Some(colors),
            dark_syntax: syntax,
            ..Default::default()
        };
        let json = theme.export();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["appearance"], "dark");
        assert_eq!(value["id"], "night");
        assert!(value["colors"].get("diffAdded").is_none());
        assert_eq!(value["perihelion"]["dark"]["diffAdded"], "#00ff00");
        assert_eq!(parse_theme_import(&json).unwrap().theme, theme);
        // Written when the app was called Tempa.
        let old = json.replace("\"perihelion\"", "\"tempa\"");
        assert_ne!(old, json);
        assert_eq!(parse_theme_import(&old).unwrap().theme, theme);
    }

    #[test]
    fn hostile_or_broken_files_are_refused() {
        let base = r##""version":1,"name":"A","appearance":"dark""##;
        for bad in [
            "[]".to_owned(),
            "{".to_owned(),
            r##"{"version":2}"##.to_owned(),
            format!("{{{base}}}"),
            format!(r##"{{{base},"colors":{{}}}}"##),
            format!(r##"{{{base},"colors":{{"nope":"#000"}}}}"##),
            format!(r##"{{{base},"colors":{{"canvas":"url(/etc/passwd)"}}}}"##),
            format!(r##"{{{base},"colors":{{"canvas":"#000"}},"variants":{{"dark":{{}}}}}}"##),
            format!(r##"{{ /* c */ {base},"colors":{{"canvas":"#000"}}}}"##),
            "x".repeat(THEME_FILE_MAX_BYTES + 1),
        ] {
            assert!(file(&bad).is_err(), "{}", &bad[..bad.len().min(80)]);
        }
    }

    #[test]
    fn names_make_ids_that_are_safe_and_free() {
        assert_eq!(theme_id_from_name("  My Theme! "), "my-theme");
        assert_eq!(theme_id_from_name("Grove"), "grove-custom");
        assert!(theme_id_from_name("Tokyo 夜").starts_with("theme-"));
        let taken = [CustomTheme {
            id: "night".into(),
            ..Default::default()
        }];
        assert_eq!(
            unique_theme_name("Night", &taken),
            ("Night 2".into(), "night-2".into())
        );
    }

    #[test]
    fn jsonc_comments_and_trailing_commas_are_removed_outside_strings() {
        let out = strip_jsonc("{ // c\n \"a\": \"// ,}\", /* x */ \"b\": [1, ], }");
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["a"], "// ,}");
        assert_eq!(value["b"], serde_json::json!([1]));
    }

    #[test]
    fn background_images_are_checked_copied_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let source = dir.path().join("pick.bin");
        std::fs::write(&source, b"GIF89a").unwrap();
        assert!(engine.set_background_image(&source, |_| Ok(())).is_err());
        std::fs::write(&source, b"\x89PNG\r\n\x1a\nrest").unwrap();
        let name = engine.set_background_image(&source, |_| Ok(())).unwrap();
        assert!(name.ends_with(".png"));
        assert!(engine.background_image_path(&name).is_file());
        assert_eq!(
            engine.background_image_path("../../x.png"),
            dir.path().join("x.png")
        );
        // A damaged image replaces nothing, and a good one keeps the old file
        // until the setting that names it is saved.
        let refused = engine.set_background_image(&source, |_| Err("damaged"));
        assert_eq!(refused.unwrap_err().to_string(), "damaged");
        // Names are stamped to the millisecond.
        std::thread::sleep(std::time::Duration::from_millis(2));
        let next = engine.set_background_image(&source, |_| Ok(())).unwrap();
        assert!(engine.background_image_path(&name).is_file());
        engine.remove_background_images(Some(&next));
        assert!(!engine.background_image_path(&name).exists());
        assert!(engine.background_image_path(&next).is_file());
        let name = next;
        engine.remove_background_images(None);
        assert!(!engine.background_image_path(&name).exists());
        let big = std::fs::File::create(&source).unwrap();
        big.set_len(BACKGROUND_MAX_BYTES + 1).unwrap();
        assert!(engine.set_background_image(&source, |_| Ok(())).is_err());
    }

    #[test]
    fn custom_themes_persist_under_unique_names() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let theme = CustomTheme {
            name: "Mine".into(),
            dark: Some(default_theme_colors(true)),
            ..Default::default()
        };
        assert_eq!(engine.add_custom_theme(theme.clone()).unwrap().id, "mine");
        assert_eq!(engine.add_custom_theme(theme).unwrap().id, "mine-2");
        assert_eq!(engine.custom_themes().unwrap().len(), 2);
    }
}
