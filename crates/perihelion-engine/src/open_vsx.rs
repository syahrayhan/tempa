//! Themes from Open VSX, as T3 Code's `openVsxThemes.ts` finds and reads them.
//! Only the search words are sent, and nothing before the user searches. Every
//! answer is untrusted: it is capped in size and time, asked for over HTTPS
//! from the registry and the hosts it sends files from, and checked. A package
//! is read in memory (`vsix.rs`); only the themes it names are kept.

use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use url::Url;

use crate::text_generation::run;
use crate::theme_file::{CustomTheme, strip_jsonc, theme_id_from_name};
use crate::untrusted::label;
use crate::vsix::{Vsix, package_path};
use crate::{sha256, theme_vscode};

const ORIGIN: &str = "https://open-vsx.org";
/// Where Open VSX sends a file from when it does not serve it itself.
const FILE_HOSTS: [&str; 2] = [
    "openvsx.eclipsecontent.org",
    "openvsxorg.blob.core.windows.net",
];
const SIZE: &str = "16";
const RESULTS: usize = 8;
const MAX_VSIX: u64 = 20 * 1024 * 1024;
const MAX_SEARCH: u64 = 512 * 1024;
const MAX_DETAIL: u64 = 256 * 1024;
const MAX_MANIFEST: u64 = 256 * 1024;
const MAX_ICON: u64 = 256 * 1024;
const MAX_THEME: usize = 256 * 1024;
const MAX_THEMES: usize = 40;
const MAX_INCLUDE_DEPTH: usize = 8;
const MAX_THEME_FILES: usize = MAX_THEMES * MAX_INCLUDE_DEPTH;
const MAX_TOKEN_RULES: usize = 2_000;
/// Theme files of one package, unpacked, all together.
const MAX_THEME_TEXT: usize = 8 * 1024 * 1024;
const MAX_COLOR_VALUE: usize = 128;
/// Characters of an extension's or a theme's name from outside.
const MAX_NAME: usize = 80;
/// Scopes of one token rule, and the length of each.
const MAX_SCOPES: usize = 256;
const MAX_SCOPE: usize = 256;
/// A rule's scopes written as one string with commas.
const MAX_SCOPE_LIST: usize = 4_096;
/// The colours of a theme file that are read: T3's list.
const WORKBENCH_COLORS: [&str; 48] = [
    "activityBar.background",
    "activityBarBadge.background",
    "badge.background",
    "button.background",
    "button.foreground",
    "button.hoverBackground",
    "contrastBorder",
    "descriptionForeground",
    "disabledForeground",
    "dropdown.background",
    "dropdown.border",
    "editor.background",
    "editor.foreground",
    "editor.findMatchBackground",
    "editor.findMatchForeground",
    "editor.findMatchHighlightBackground",
    "editor.findMatchHighlightForeground",
    "editor.selectionBackground",
    "editorCursor.foreground",
    "editorError.foreground",
    "editorGroup.border",
    "editorPane.background",
    "editorWarning.foreground",
    "editorWidget.background",
    "errorForeground",
    "focusBorder",
    "foreground",
    "input.background",
    "input.border",
    "input.placeholderForeground",
    "list.activeSelectionBackground",
    "list.hoverBackground",
    "list.inactiveSelectionBackground",
    "menu.background",
    "panel.background",
    "panel.border",
    "progressBar.background",
    "quickInput.background",
    "scrollbarSlider.background",
    "sideBar.background",
    "sideBar.border",
    "sideBar.foreground",
    "terminal.background",
    "terminal.foreground",
    "terminal.selectionBackground",
    "terminalCursor.foreground",
    "textCodeBlock.background",
    "textLink.foreground",
];
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const PACKAGE_TIMEOUT: Duration = Duration::from_secs(60);
const LICENSES: [&str; 9] = [
    "0BSD",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "CC0-1.0",
    "ISC",
    "MIT",
    "MPL-2.0",
    "Unlicense",
];

/// How results are ordered, in T3's words and order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeSort {
    #[default]
    Downloads,
    Rating,
    Newest,
    Relevance,
}

impl ThemeSort {
    pub const ALL: [Self; 4] = [Self::Downloads, Self::Rating, Self::Newest, Self::Relevance];

    pub fn label(self) -> &'static str {
        match self {
            Self::Downloads => "Most downloaded",
            Self::Rating => "Best rated",
            Self::Newest => "Newest",
            Self::Relevance => "Most relevant",
        }
    }

    fn value(self) -> &'static str {
        match self {
            Self::Downloads => "downloadCount",
            Self::Rating => "rating",
            Self::Newest => "timestamp",
            Self::Relevance => "relevance",
        }
    }
}

/// An extension with color themes that can be installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeExtension {
    /// `namespace.name`.
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub description: String,
    pub downloads: u64,
    /// The icon's file, when it has a small one.
    pub icon: Option<Vec<u8>>,
    /// Where its source is, over HTTPS.
    pub source_url: Option<String>,
    pub version: String,
    license: String,
    manifest_url: String,
    sha256_url: String,
    vsix_url: String,
    icon_url: Option<String>,
}

impl ThemeExtension {
    /// What [`CustomTheme::collection`] of its themes says.
    pub fn collection(&self) -> String {
        format!("open-vsx:{}", self.id.to_lowercase())
    }
}

/// Why a request gave no answer.
#[derive(Debug, PartialEq)]
enum Failed {
    TooLarge,
    /// Anything but a 2xx answer, or an address that is not allowed.
    Refused,
    /// `curl`'s own words, such as a timeout.
    Said(String),
}

/// Where themes are searched; only tests use another origin than Open VSX.
#[derive(Clone, Debug)]
pub struct ThemeRegistry {
    origin: String,
    /// Once set, its requests end.
    cancel: Arc<AtomicBool>,
}

impl Default for ThemeRegistry {
    fn default() -> Self {
        Self {
            origin: ORIGIN.to_owned(),
            cancel: Arc::default(),
        }
    }
}

impl ThemeRegistry {
    /// A registry on this computer, for tests.
    pub fn local(port: u16) -> Self {
        Self {
            origin: format!("http://127.0.0.1:{port}"),
            cancel: Arc::default(),
        }
    }

    /// The same registry, whose requests end once `cancel` is set.
    pub fn cancelled_by(&self, cancel: Arc<AtomicBool>) -> Self {
        Self {
            origin: self.origin.clone(),
            cancel,
        }
    }

    /// `url` when it is one of the registry's own.
    fn own(&self, url: &str) -> Option<Url> {
        let url = Url::parse(url).ok()?;
        let origin = Url::parse(&self.origin).ok()?;
        (url.scheme() == origin.scheme()
            && url.host_str() == origin.host_str()
            && url.port_or_known_default() == origin.port_or_known_default()
            && url.username().is_empty()
            && url.password().is_none())
        .then_some(url)
    }

    /// Where the registry may send a request on to.
    fn follows(&self, url: &str) -> Option<Url> {
        self.own(url).or_else(|| {
            let url = Url::parse(url).ok()?;
            (url.scheme() == "https"
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url
                    .host_str()
                    .is_some_and(|host| FILE_HOSTS.contains(&host)))
            .then_some(url)
        })
    }

    /// A `GET`, or a `HEAD` answering its headers, of at most `limit` bytes.
    /// Redirects are followed by hand, so that each address is checked first.
    fn fetch(
        &self,
        url: &str,
        head: bool,
        limit: u64,
        timeout: Duration,
    ) -> Result<Vec<u8>, Failed> {
        let deadline = Instant::now() + timeout;
        let mut url = self.own(url).ok_or(Failed::Refused)?;
        for _ in 0..4 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Failed::Said("Open VSX took too long to respond.".into()));
            }
            let mut command = Command::new(if cfg!(unix) { "/usr/bin/curl" } else { "curl" });
            // `-q` first: no user curlrc. Without `--location` no redirect is followed.
            command.args(["-q", "--silent", "--globoff", "--tlsv1.2"]);
            command.args(["--proto", &format!("={}", url.scheme())]);
            command.args(["--max-time", &left.as_secs().max(1).to_string()]);
            command.args(["--max-filesize", &limit.to_string()]);
            command.args(["--write-out", "\n%{http_code} %{redirect_url}"]);
            if url.scheme() == "http" {
                command.args(["--noproxy", "*"]);
            }
            if head {
                command.arg("--head");
            }
            command.arg(url.as_str());
            // Room for the status line and a redirect's address.
            let cap = limit + 8 * 1024;
            // Set on this thread, as a search asks from several.
            let answer = perihelion_git::cancellable(self.cancel.clone(), || {
                run("Open VSX", &mut command, None, left, cap)
            });
            let out = answer.map_err(|error| {
                if error.ends_with("too much text.") {
                    Failed::TooLarge
                } else {
                    Failed::Said(error)
                }
            })?;
            match out.status.code() {
                Some(0) => {}
                Some(63) => return Err(Failed::TooLarge),
                Some(28) => return Err(Failed::Said("Open VSX took too long to respond.".into())),
                _ => return Err(Failed::Said("Couldn't reach Open VSX.".into())),
            }
            let mut body = out.stdout;
            let split = body
                .iter()
                .rposition(|&b| b == b'\n')
                .ok_or(Failed::Refused)?;
            let tail = String::from_utf8_lossy(&body.split_off(split)[1..]).into_owned();
            let (status, next) = tail.split_once(' ').unwrap_or((&tail, ""));
            match status {
                "200" if body.len() as u64 <= limit => return Ok(body),
                "200" => return Err(Failed::TooLarge),
                "301" | "302" | "303" | "307" | "308" => {
                    url = self.follows(next).ok_or(Failed::Refused)?;
                }
                _ => return Err(Failed::Refused),
            }
        }
        Err(Failed::Refused)
    }

    /// The extensions matching `query` whose themes can be installed, at most eight.
    pub fn search(&self, query: &str, sort: ThemeSort) -> Result<Vec<ThemeExtension>, String> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let mut url = Url::parse(&format!("{}/api/-/search", self.origin))
            .map_err(|_| "Open VSX search failed.")?;
        url.query_pairs_mut()
            .append_pair("query", query)
            .append_pair("category", "Themes")
            .append_pair("sortBy", sort.value())
            .append_pair("sortOrder", "desc")
            .append_pair("size", SIZE);
        let bytes = self
            .fetch(url.as_str(), false, MAX_SEARCH, REQUEST_TIMEOUT)
            .map_err(|failed| match failed {
                Failed::TooLarge => "Open VSX returned an unexpectedly large response.".to_owned(),
                Failed::Refused => "Open VSX search is unavailable right now.".to_owned(),
                Failed::Said(said) => said,
            })?;
        let answer: Value = serde_json::from_slice(&bytes)
            .map_err(|_| "Open VSX returned an unreadable response.")?;
        let found: Vec<(&str, &str)> = answer["extensions"]
            .as_array()
            .ok_or("Open VSX returned an unreadable search response.")?
            .iter()
            .filter_map(|e| Some((e["namespace"].as_str()?, e["name"].as_str()?)))
            .filter(|(namespace, name)| !namespace.is_empty() && !name.is_empty())
            .take(SIZE.parse().unwrap_or(RESULTS))
            .collect();
        let details: Vec<_> = std::thread::scope(|scope| {
            let workers: Vec<_> = found
                .iter()
                .map(|&(namespace, name)| scope.spawn(move || self.detail(namespace, name)))
                .collect();
            workers.into_iter().map(|worker| worker.join()).collect()
        });
        let answered: Vec<_> = details
            .into_iter()
            .filter_map(|joined| joined.ok()?.ok())
            .collect();
        if !found.is_empty() && answered.is_empty() {
            return Err("Open VSX theme details are unavailable right now.".into());
        }
        let mut results: Vec<ThemeExtension> =
            answered.into_iter().flatten().take(RESULTS).collect();
        std::thread::scope(|scope| {
            for extension in &mut results {
                scope.spawn(move || {
                    extension.icon = extension
                        .icon_url
                        .as_ref()
                        .and_then(|url| self.fetch(url, false, MAX_ICON, REQUEST_TIMEOUT).ok());
                });
            }
        });
        Ok(results)
    }

    /// One result's details: `None` when its themes cannot be installed, an
    /// error when they could not be read.
    fn detail(&self, namespace: &str, name: &str) -> Result<Option<ThemeExtension>, ()> {
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        let left = || deadline.saturating_duration_since(Instant::now());
        let mut url = Url::parse(&format!("{}/api", self.origin)).map_err(drop)?;
        url.path_segments_mut()
            .map_err(drop)?
            .push(namespace)
            .push(name);
        let bytes = self
            .fetch(url.as_str(), false, MAX_DETAIL, left())
            .map_err(drop)?;
        let value: Value = serde_json::from_slice(&bytes).map_err(drop)?;
        let Some(extension) = self.extension(&value).ok_or(())? else {
            return Ok(None);
        };
        let manifest = self
            .fetch(&extension.manifest_url, false, MAX_MANIFEST, left())
            .map_err(drop)?;
        let headers = match self.fetch(&extension.vsix_url, true, MAX_VSIX, left()) {
            Ok(headers) => headers,
            // Too large to import, or not there.
            Err(Failed::TooLarge | Failed::Refused) => return Ok(None),
            Err(Failed::Said(_)) => return Err(()),
        };
        let length = String::from_utf8_lossy(&headers)
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<u64>().ok())?
            })
            .next_back();
        if length.is_some_and(|length| length > MAX_VSIX) {
            return Ok(None);
        }
        let manifest = object(&String::from_utf8_lossy(&manifest)).ok_or(())?;
        Ok(
            (!contributions(&manifest).is_empty() && licensed(&manifest, &extension.license))
                .then_some(extension),
        )
    }

    /// `None` for malformed details, `Some(None)` for a license not supported.
    fn extension(&self, value: &Value) -> Option<Option<ThemeExtension>> {
        let text = |key: &str| value[key].as_str().unwrap_or_default().trim().to_owned();
        let file = |key: &str| {
            let url = value["files"][key].as_str()?;
            self.own(url).map(String::from)
        };
        let (namespace, name, version) = (text("namespace"), text("name"), text("version"));
        // Open VSX's own names; they are shown and become parts of addresses.
        let plain = |part: &str| {
            !part.is_empty()
                && part.len() <= 128
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        if !plain(&namespace) || !plain(&name) || version.is_empty() {
            return None;
        }
        let (manifest_url, sha256_url) = (file("manifest")?, file("sha256")?);
        let vsix_url = file("download")?;
        let license = text("license");
        if !LICENSES.contains(&license.as_str()) {
            return Some(None);
        }
        let display = label(&text("displayName"), MAX_NAME);
        let source_url = ["repository", "homepage", "url"].iter().find_map(|key| {
            let raw = value[*key]
                .as_str()
                .or_else(|| value[*key]["url"].as_str())?;
            let url = Url::parse(raw).ok()?;
            (url.scheme() == "https" && url.username().is_empty() && url.password().is_none())
                .then(|| url.into())
        });
        Some(Some(ThemeExtension {
            id: format!("{namespace}.{name}"),
            name: if display.is_empty() { name } else { display },
            publisher: namespace,
            description: label(&text("description"), 240),
            downloads: value["downloadCount"].as_u64().unwrap_or(0),
            icon: None,
            source_url,
            version,
            license,
            manifest_url,
            sha256_url,
            vsix_url,
            icon_url: file("icon"),
        }))
    }

    /// Downloads `extension` and reads every color theme it names.
    pub fn download(&self, extension: &ThemeExtension) -> Result<Vec<CustomTheme>, String> {
        let manifest = self
            .fetch(
                &extension.manifest_url,
                false,
                MAX_MANIFEST,
                REQUEST_TIMEOUT,
            )
            .map_err(|failed| match failed {
                Failed::TooLarge => "That Open VSX extension manifest is too large.".to_owned(),
                Failed::Refused => "That Open VSX extension has no readable manifest.".to_owned(),
                Failed::Said(said) => said,
            })?;
        let manifest = object(&String::from_utf8_lossy(&manifest))
            .ok_or("Extension manifest is not valid JSON.")?;
        check_count(contributions(&manifest).len())?;
        let package = self
            .fetch(&extension.vsix_url, false, MAX_VSIX, PACKAGE_TIMEOUT)
            .map_err(|failed| match failed {
                Failed::TooLarge => {
                    "That theme extension is too large to import safely.".to_owned()
                }
                Failed::Refused => "That Open VSX theme could not be downloaded.".to_owned(),
                Failed::Said(said) => said,
            })?;
        let checksum = self
            .fetch(&extension.sha256_url, false, 256, REQUEST_TIMEOUT)
            .map_err(|failed| match failed {
                Failed::TooLarge => "That Open VSX checksum response is invalid.".to_owned(),
                Failed::Refused => "That Open VSX theme has no readable checksum.".to_owned(),
                Failed::Said(said) => said,
            })?;
        let checksum = String::from_utf8_lossy(&checksum);
        let expected = checksum
            .split_whitespace()
            .next()
            .filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("That Open VSX theme has an invalid checksum.")?;
        if !sha256::hex(&package).eq_ignore_ascii_case(expected) {
            return Err("That Open VSX theme failed its integrity check.".into());
        }
        // Its paths come from the package.
        themes_in(&package, extension).map_err(|error| label(&error, 300))
    }
}

/// A JSON object, comments and trailing commas allowed.
fn object(source: &str) -> Option<Value> {
    let source = source.trim_start_matches('\u{feff}');
    serde_json::from_str(&strip_jsonc(source))
        .ok()
        .filter(Value::is_object)
}

fn contributions(manifest: &Value) -> Vec<&Value> {
    let themes = manifest["contributes"]["themes"].as_array();
    themes
        .into_iter()
        .flatten()
        .filter(|t| t.is_object())
        .collect()
}

fn check_count(themes: usize) -> Result<(), String> {
    match themes {
        0 => Err("That extension does not contain color themes.".into()),
        n if n > MAX_THEMES => {
            Err("That extension contains too many color themes to import safely.".into())
        }
        _ => Ok(()),
    }
}

fn licensed(manifest: &Value, license: &str) -> bool {
    manifest["license"]
        .as_str()
        .is_some_and(|l| l.trim().eq_ignore_ascii_case(license))
}

/// `text` when it is a string of at most `limit` bytes.
fn short(text: &Value, limit: usize) -> Option<&str> {
    text.as_str().filter(|text| text.len() <= limit)
}

/// The parts of a token rule that are read, each bounded; `None` when there is
/// nothing to read, or a scope too long to keep, which would else widen it.
fn token_rule(rule: &Value) -> Option<Value> {
    let settings: serde_json::Map<String, Value> = ["foreground", "fontStyle"]
        .into_iter()
        .filter_map(|key| {
            let value = short(&rule["settings"][key], MAX_COLOR_VALUE)?;
            Some((key.to_owned(), value.into()))
        })
        .collect();
    if !rule["settings"].is_object() {
        return None;
    }
    let mut kept = json!({ "settings": settings });
    match &rule["scope"] {
        Value::Null => {}
        Value::Array(scopes) => {
            let scopes: Vec<&str> = scopes
                .iter()
                .filter_map(|scope| short(scope, MAX_SCOPE))
                .take(MAX_SCOPES)
                .collect();
            if scopes.is_empty() {
                return None;
            }
            kept["scope"] = scopes.into();
        }
        scope => kept["scope"] = short(scope, MAX_SCOPE_LIST)?.into(),
    }
    Some(kept)
}

fn token_rules(rules: &[Value]) -> Vec<Value> {
    rules
        .iter()
        .take(MAX_TOKEN_RULES)
        .filter_map(token_rule)
        .collect()
}

/// What T3's `sanitizeThemeObject` keeps of a theme file: `include`, the known
/// colours and the token colours. Everything else is dropped before the file is
/// cached or merged.
fn sanitized(mut theme: Value) -> Value {
    let colors: serde_json::Map<String, Value> = WORKBENCH_COLORS
        .into_iter()
        .filter_map(|key| {
            let color = short(&theme["colors"][key], MAX_COLOR_VALUE)?;
            Some((key.to_owned(), color.into()))
        })
        .collect();
    let mut kept = json!({ "colors": colors });
    if theme["include"].is_string() {
        kept["include"] = theme["include"].take();
    }
    match &theme["tokenColors"] {
        Value::Array(rules) => kept["tokenColors"] = token_rules(rules).into(),
        Value::String(file) if !file.trim().is_empty() => {
            kept["tokenColors"] = theme["tokenColors"].take();
        }
        _ => {}
    }
    kept
}

/// The theme files of one package, each read once.
struct Files<'a> {
    vsix: Vsix<'a>,
    /// Each file sanitized, without what it includes: together no larger than
    /// the text read.
    themes: HashMap<String, Value>,
    read: usize,
    text: usize,
}

impl Files<'_> {
    fn text(&mut self, path: &str) -> Result<String, String> {
        self.read += 1;
        if self.read > MAX_THEME_FILES {
            return Err("That extension references too many theme files.".into());
        }
        let text = self.vsix.text(path, path, MAX_THEME)?;
        self.text += text.len();
        if self.text > MAX_THEME_TEXT {
            return Err("That extension package's themes are too large to import safely.".into());
        }
        Ok(text)
    }

    /// The theme at `path` by itself, its token file read.
    fn own(&mut self, path: &str) -> Result<Value, String> {
        if let Some(theme) = self.themes.get(path) {
            return Ok(theme.clone());
        }
        // The file's text and everything parsed from it go with this statement.
        let mut theme = sanitized(
            object(&self.text(path)?).ok_or_else(|| format!("{path} is not valid JSON."))?,
        );
        if let Some(file) = theme["tokenColors"].as_str() {
            let file = package_path(file, path)?;
            let rules = textmate_rules(&self.text(&file)?)
                .ok_or_else(|| format!("{file} is not a TextMate theme."))?;
            let rules = token_rules(&rules);
            // VS Code turns a token file's unscoped rule into the editor foreground.
            let foreground = rules
                .iter()
                .rfind(|rule| rule["scope"].is_null())
                .and_then(|rule| rule["settings"]["foreground"].as_str());
            if let Some(foreground) = foreground {
                theme["colors"]["editor.foreground"] = foreground.into();
            }
            theme["tokenColors"] = rules.into();
        }
        self.themes.insert(path.to_owned(), theme.clone());
        Ok(theme)
    }

    /// The theme at `path`, the file it includes merged under it.
    fn theme(&mut self, path: &str, ancestors: &mut Vec<String>) -> Result<Value, String> {
        if ancestors.len() >= MAX_INCLUDE_DEPTH {
            return Err("Theme includes are nested too deeply.".into());
        }
        if ancestors.iter().any(|a| a == path) {
            return Err("Theme includes contain a cycle.".into());
        }
        let theme = self.own(path)?;
        let Some(include) = theme["include"].as_str() else {
            return Ok(theme);
        };
        let include = package_path(include, path)?;
        ancestors.push(path.to_owned());
        let base = self.theme(&include, ancestors);
        ancestors.pop();
        Ok(included(base?, theme))
    }
}

/// `theme` over the `base` it includes.
fn included(base: Value, theme: Value) -> Value {
    // Later rules win ties, so the including theme's rules follow its base's.
    let rules: Vec<Value> = [&base, &theme]
        .iter()
        .filter_map(|v| v["tokenColors"].as_array())
        .flatten()
        .cloned()
        .collect();
    let (Value::Object(mut merged), Value::Object(theme)) = (base, theme) else {
        return Value::Null;
    };
    let mut colors = merged
        .get("colors")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    colors.extend(
        theme
            .get("colors")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
    );
    merged.extend(theme);
    merged.insert("colors".into(), Value::Object(colors));
    merged.insert("tokenColors".into(), rules.into());
    Value::Object(merged)
}

/// The rules of a `.tmTheme` property list.
fn textmate_rules(source: &str) -> Option<Vec<Value>> {
    // The property list's document type is not read; any other is refused.
    let source = source.trim_start_matches('\u{feff}');
    let source = match source.find("<!DOCTYPE plist") {
        Some(at) => {
            let end = at + source[at..].find('>')?;
            format!("{}{}", &source[..at], &source[end + 1..])
        }
        None => source.to_owned(),
    };
    let document = roxmltree::Document::parse(&source).ok()?;
    let root = document.root_element();
    if !root.has_tag_name("plist") {
        return None;
    }
    let theme = plist(root.first_element_child()?, 0);
    let rules = theme["settings"].as_array()?;
    Some(rules.iter().take(MAX_TOKEN_RULES).cloned().collect())
}

fn plist(node: roxmltree::Node, depth: usize) -> Value {
    // A rule is four levels down; nothing a theme needs is deeper.
    if depth > 8 {
        return Value::Null;
    }
    let mut children = node.children().filter(roxmltree::Node::is_element);
    match node.tag_name().name() {
        "dict" => {
            let mut map = serde_json::Map::new();
            while let (Some(key), Some(value)) = (children.next(), children.next()) {
                if key.has_tag_name("key") {
                    let key = key.text().unwrap_or_default().to_owned();
                    map.insert(key, plist(value, depth + 1));
                }
            }
            map.into()
        }
        "array" => children.map(|child| plist(child, depth + 1)).collect(),
        "string" => node.text().unwrap_or_default().into(),
        _ => Value::Null,
    }
}

/// The themes a checked package holds, light and dark variants paired.
fn themes_in(package: &[u8], extension: &ThemeExtension) -> Result<Vec<CustomTheme>, String> {
    let vsix = Vsix::open(package)?;
    let manifest = vsix.text("extension/package.json", "Extension manifest", MAX_THEME)?;
    let manifest = object(&manifest).ok_or("Extension manifest is not valid JSON.")?;
    let publisher = manifest["publisher"].as_str().unwrap_or_default();
    let name = manifest["name"].as_str().unwrap_or_default();
    if !publisher.eq_ignore_ascii_case(&extension.publisher)
        || !format!("{publisher}.{name}").eq_ignore_ascii_case(&extension.id)
        || manifest["version"].as_str() != Some(&extension.version)
    {
        return Err("That extension package does not match the selected Open VSX theme.".into());
    }
    if !licensed(&manifest, &extension.license) {
        return Err("That extension package does not match its advertised license.".into());
    }
    let listed = contributions(&manifest);
    check_count(listed.len())?;

    let mut files = Files {
        vsix,
        themes: HashMap::new(),
        read: 0,
        text: 0,
    };
    let mut parsed = Vec::new();
    for contribution in listed {
        let failed = || "One or more color themes in that extension could not be imported safely.";
        let path = contribution["path"].as_str().ok_or_else(failed)?;
        let path = package_path(path, "extension/")?;
        let mut theme = files.theme(&path, &mut Vec::new())?;
        let named = label(contribution["label"].as_str().unwrap_or_default(), MAX_NAME);
        theme["displayName"] = match named.is_empty() {
            true => extension.name.clone(),
            false => named,
        }
        .into();
        let kind = match contribution["uiTheme"].as_str() {
            Some("vs") => Some("light"),
            Some("vs-dark") => Some("dark"),
            Some(high @ ("hc-black" | "hc-light")) => Some(high),
            _ => None,
        };
        if let Some(kind) = kind {
            theme["type"] = kind.into();
        }
        if !theme_vscode::is_vscode_theme(&theme) {
            return Err(failed().into());
        }
        let theme = theme_vscode::parse(&theme).map_err(|_| failed())?;
        parsed.push((theme, path));
    }
    Ok(identified(parsed, extension))
}

/// Names that differ, variants paired, and T3's ids: they stay the same when
/// the extension is updated, so the user's choice of theme does too.
fn identified(parsed: Vec<(CustomTheme, String)>, extension: &ThemeExtension) -> Vec<CustomTheme> {
    let extension_id = extension.id.to_lowercase();
    let id_of = |source: &str| {
        let hash = sha256::hex(format!("{extension_id}:{source}").as_bytes());
        format!("ovx-theme-{}", &hash[..12])
    };
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (theme, _) in &parsed {
        *counts.entry(theme_id_from_name(&theme.name)).or_default() += 1;
    }
    let mut seen_paths: HashMap<&str, usize> = HashMap::new();
    let mut themes: Vec<CustomTheme> = parsed
        .iter()
        .map(|(theme, path)| {
            let mut theme = theme.clone();
            // Themes of the same name are told apart by their files' names.
            if counts[&theme_id_from_name(&theme.name)] > 1 {
                let file = path.rsplit('/').next().unwrap_or_default();
                let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
                let named = label(&theme_vscode::humanize(stem), MAX_NAME);
                if !named.is_empty() && !named.eq_ignore_ascii_case(&theme.name) {
                    theme.name = truncated(&named);
                }
            }
            let earlier = seen_paths.entry(path).or_default();
            theme.id = match *earlier {
                0 => id_of(path),
                n => id_of(&format!("{path}\0{n}")),
            };
            *earlier += 1;
            theme
        })
        .collect();
    number_duplicates(&mut themes);
    let mut themes = paired(themes, |light, dark| {
        let mut ids = [light, dark];
        ids.sort_unstable();
        id_of(&ids.join(":"))
    });
    number_duplicates(&mut themes);
    for theme in &mut themes {
        theme.collection = Some(extension.collection());
    }
    themes
}

fn truncated(name: &str) -> String {
    name.chars().take(48).collect::<String>().trim().to_owned()
}

/// A second theme of a name is `name 2`, a third `name 3`.
fn number_duplicates(themes: &mut [CustomTheme]) {
    let taken: HashSet<String> = themes.iter().map(|t| theme_id_from_name(&t.name)).collect();
    let mut seen = HashSet::new();
    for theme in themes {
        if seen.insert(theme_id_from_name(&theme.name)) {
            continue;
        }
        for n in 2..100 {
            let suffix = format!(" {n}");
            let stem: String = theme.name.chars().take(48 - suffix.len()).collect();
            let name = format!("{}{suffix}", stem.trim_end());
            let id = theme_id_from_name(&name);
            if !taken.contains(&id) && seen.insert(id) {
                theme.name = name;
                break;
            }
        }
    }
}

/// The name without the words "light" and "dark" and what they leave behind.
fn without_appearance(name: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    let mut dropped = false;
    for c in name.chars().map(Some).chain([None]) {
        match c {
            Some(c) if c.is_alphanumeric() || c == '_' => word.push(c),
            c => {
                if word.eq_ignore_ascii_case("light") || word.eq_ignore_ascii_case("dark") {
                    dropped = true;
                } else {
                    out.push_str(&word);
                }
                word.clear();
                out.extend(c);
            }
        }
    }
    if !dropped {
        return name.to_owned();
    }
    let mut out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    for (from, to) in [("( ", "("), (" )", ")"), ("[ ", "["), (" ]", "]")] {
        out = out.replace(from, to);
    }
    let out = out.replace("()", "").replace("[]", "");
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    out.trim_matches(|c: char| c.is_whitespace() || "-–—:/|·•".contains(c))
        .to_owned()
}

/// "Name Light" and "Name Dark" as one theme with both, as T3 pairs them.
fn paired(themes: Vec<CustomTheme>, id: impl Fn(&str, &str) -> String) -> Vec<CustomTheme> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (ix, theme) in themes.iter().enumerate() {
        let key = without_appearance(&theme.name);
        let single = theme.light.is_some() != theme.dark.is_some();
        if !single || key == theme.name || !key.chars().any(char::is_alphanumeric) {
            continue;
        }
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, group)) => group.push(ix),
            None => groups.push((key, vec![ix])),
        }
    }
    // Two lone variants also pair across letter case, unless a third one matches.
    for first in 0..groups.len() {
        let folded = groups[first].0.to_lowercase();
        let lone: Vec<usize> = (0..groups.len())
            .filter(|&g| groups[g].1.len() == 1 && groups[g].0.to_lowercase() == folded)
            .collect();
        if let [a, b] = lone[..] {
            let other = std::mem::take(&mut groups[b].1);
            groups[a].1.extend(other);
        }
    }
    let mut slots: Vec<Option<CustomTheme>> = themes.into_iter().map(Some).collect();
    for (key, group) in groups {
        let [a, b] = group[..] else { continue };
        let (Some(first), Some(second)) = (&slots[a], &slots[b]) else {
            continue;
        };
        if first.light.is_some() == second.light.is_some() {
            continue;
        }
        let (light, dark) = match first.light {
            Some(_) => (first, second),
            None => (second, first),
        };
        let pair = CustomTheme {
            id: id(&light.id, &dark.id),
            name: truncated(&key),
            light: light.light.clone(),
            dark: dark.dark.clone(),
            light_syntax: light.light_syntax.clone(),
            dark_syntax: dark.dark_syntax.clone(),
            collection: None,
        };
        slots[a.min(b)] = Some(pair);
        slots[a.max(b)] = None;
    }
    slots.into_iter().flatten().collect()
}

#[cfg(test)]
#[path = "open_vsx_tests.rs"]
mod tests;
