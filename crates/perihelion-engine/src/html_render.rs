//! Pages agents show in their replies (T3 Code's visual replies): read and
//! checked here, then stored with the chat. The app draws them.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use perihelion_core::{Item, ItemId, ThreadId};
use perihelion_store::HTML_RENDER_DETAIL;
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::settings::RuntimeMode;

mod checks;
mod markup;
mod proxy;
mod sandbox;

pub use proxy::public_proxy_port;
pub use sandbox::{
    PageEvent, browser_document, content_rules, page_event, preview_document, visual_document,
};

/// The tool agents publish with.
pub const HTML_RENDER_TOOL: &str = "html_render";
/// The tool agents look at a page with before they publish it.
pub const HTML_PREVIEW_TOOL: &str = "html_preview";
/// The page is drawn this wide when the agent names none.
const COLUMN_WIDTH: u64 = 728;
/// The narrowest and the widest preview.
const PREVIEW_WIDTHS: (u64, u64) = (240, 1600);
pub const HTML_RENDER_MIN_HEIGHT: u32 = 80;
pub const HTML_RENDER_MAX_HEIGHT: u32 = 2000;
const MAX_TITLE: usize = 200;
const MAX_HTML_ARGUMENT: usize = 512_000;
const MAX_PAGE_BYTES: usize = 25 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Characters of a page's visible text kept in the chat.
const MAX_TEXT: usize = 20_000;

const PAGE_RULES: &str = "Self-contained: inline <style> and <script>. Local images as \
    absolute paths are inlined in full-access chats. Remote public URLs load as-is. Relative \
    paths do not load; embed fonts and other local files as data: URIs. Let content set height: \
    vh, vb, vmax and their s/d/l variants are rejected; height:100% on html/body loops.";
const LAYOUT_GUIDE: &str = "Frame width is reply width (about 720px), on the chat background. \
    Leave html, body and the outer element with no background color, no outer card, border, \
    banner title or side padding. Perihelion adds an overridable 8px html gutter. Use fluid widths; \
    wrap wide tables in overflow-x:auto divs. A box that needs its own background gets 16px \
    padding and var(--radius) corners. Give charts fixed pixel heights.";
const THEME_GUIDE: &str = "Use theme CSS variables on :root, not fixed colors: --background, \
    --foreground, --muted, --card, --popover, --secondary, --border, --ring, --primary, \
    --accent, --destructive, --warning, --success, --info, --code-background (most have a \
    matching -foreground; accent, destructive and warning also have -surface), --chart-1 to \
    --chart-6, --radius, --font-sans, --font-mono. The base sheet sets background, text and font.";

/// What `tools/list` says about [`HTML_RENDER_TOOL`]; `preview` when
/// [`HTML_PREVIEW_TOOL`] is offered too.
pub(crate) fn tool(preview: bool) -> Value {
    let (check, height) = if preview {
        (
            " Check it with html_preview first.",
            " Use the contentHeight from html_preview.",
        )
    } else {
        ("", "")
    };
    json!({
        "name": HTML_RENDER_TOOL,
        "description": format!(
            "Show a finished HTML page (chart, diagram, mockup) inline in this chat, above your \
             final reply. Do not announce or restate the page.{check} {PAGE_RULES} {LAYOUT_GUIDE} \
             {THEME_GUIDE}"
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Absolute path to a full HTML document, not a fragment. Full-access chats only."},
                "html": {"type": "string", "minLength": 1, "maxLength": MAX_HTML_ARGUMENT},
                "title": {"type": "string", "minLength": 1, "maxLength": MAX_TITLE},
                "height": {"type": "integer", "description": format!(
                    "Frame height in CSS pixels, {HTML_RENDER_MIN_HEIGHT} to {HTML_RENDER_MAX_HEIGHT}.{height}"
                )}
            },
            "required": ["title", "height"]
        },
        "annotations": {"readOnlyHint": true, "openWorldHint": true}
    })
}

/// What `tools/list` says about [`HTML_PREVIEW_TOOL`].
pub(crate) fn preview_tool() -> Value {
    json!({
        "name": HTML_PREVIEW_TOOL,
        "description": format!(
            "Check HTML before html_render. Returns PNG, contentHeight, and console output. \
             {PAGE_RULES} Theme and layout rules are in html_render."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Absolute path to a full HTML document, not a fragment. Full-access chats only."},
                "html": {"type": "string", "minLength": 1, "maxLength": MAX_HTML_ARGUMENT},
                "width": {"type": "integer", "description": format!(
                    "CSS pixels, {} to {}. Default {COLUMN_WIDTH}. Use about 390 for phones.",
                    PREVIEW_WIDTHS.0, PREVIEW_WIDTHS.1
                )},
                "appearance": {"type": "string", "enum": ["dark", "light"], "description": "Override viewer mode."}
            }
        },
        "annotations": {"readOnlyHint": true, "openWorldHint": true}
    })
}

/// A checked page to draw for [`HTML_PREVIEW_TOOL`].
#[derive(Debug)]
pub struct HtmlPreview {
    pub page: String,
    /// Local images that could not be read.
    pub missing: Vec<String>,
    pub width: u32,
    /// `None` for the mode the user sees.
    pub dark: Option<bool>,
}

/// A published page, as its chat item names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HtmlRender {
    pub title: String,
    /// The height the agent asked for, in CSS pixels, within the bounds.
    pub height: u32,
}

/// The page `item` shows, if it is one.
pub fn html_render_of(item: &Item) -> Option<HtmlRender> {
    let detail = item.detail.as_ref()?.get(HTML_RENDER_DETAIL)?;
    let title = detail.get("title")?.as_str()?;
    let height = detail.get("height")?.as_u64()?;
    Some(HtmlRender {
        title: title.chars().take(MAX_TITLE).collect(),
        height: clamp_height(height),
    })
}

fn clamp_height(height: u64) -> u32 {
    u32::try_from(height)
        .unwrap_or(HTML_RENDER_MAX_HEIGHT)
        .clamp(HTML_RENDER_MIN_HEIGHT, HTML_RENDER_MAX_HEIGHT)
}

fn too_large() -> String {
    "With its images inlined the page is over 25 MiB, the limit. Use smaller images.".into()
}

/// A page read from disk: an `.html` document outside Perihelion's own data, opened
/// without following links, so nothing else is read under that name.
fn read_page(path: &str, data_dir: &Path) -> Result<String, String> {
    let unreadable = || {
        format!(
            "{path} is not a readable HTML document. Pass an absolute path to a regular .html \
             file that starts with <!doctype html> or <html>, or pass html instead."
        )
    };
    let asked = PathBuf::from(path);
    if !asked.is_absolute() {
        return Err(unreadable());
    }
    let real = asked.canonicalize().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!(
                "{path} does not exist. Write the file first or fix the path, or pass html instead."
            )
        } else {
            unreadable()
        }
    })?;
    let html_name = real.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
    });
    let own = data_dir
        .canonicalize()
        .is_ok_and(|data| real.starts_with(data));
    if !html_name || own {
        return Err(unreadable());
    }
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        open.custom_flags(flags.bits() as i32);
    }
    let file = open.open(&real).map_err(|_| unreadable())?;
    let info = file.metadata().map_err(|_| unreadable())?;
    // A second hard link could give any file an .html name.
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&info) != 1 {
        return Err(unreadable());
    }
    if !info.is_file() {
        return Err(unreadable());
    }
    if info.len() > MAX_PAGE_BYTES as u64 {
        return Err(format!("{path} is over 25 MiB, the limit for a page."));
    }
    let mut bytes = Vec::new();
    file.take(MAX_PAGE_BYTES as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable())?;
    let html = String::from_utf8_lossy(&bytes).into_owned();
    let start: String = html
        .trim_start_matches('\u{feff}')
        .trim_start()
        .chars()
        .take(15)
        .collect::<String>()
        .to_ascii_lowercase();
    let document = ["<!doctype html", "<html"].iter().any(|head| {
        start
            .strip_prefix(head)
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_whitespace() || c == '>'))
    });
    if document {
        Ok(html)
    } else {
        Err(unreadable())
    }
}

impl Engine {
    /// Checks the page `caller`'s agent passed to [`HTML_RENDER_TOOL`] and adds
    /// it to the chat's running turn.
    pub(crate) fn publish_html_render(
        &self,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<Value, String> {
        let title = args["title"].as_str().unwrap_or("").trim();
        if title.is_empty() || title.chars().count() > MAX_TITLE {
            return Err(format!(
                "title is required, at most {MAX_TITLE} characters."
            ));
        }
        let Some(height) = args["height"].as_u64() else {
            return Err("height is required, in CSS pixels.".into());
        };
        let (html, missing) = self.page_source(caller, args)?;
        if !missing.is_empty() {
            return Err(format!(
                "These local images could not be read: {}. Use absolute paths to existing image \
                 files, or remove them.",
                missing.join(", ")
            ));
        }
        let height = clamp_height(height);
        let seen = markup::visible_text(&html, MAX_TEXT);
        let text = format!("Visual: {title}\n{seen}");
        let detail = json!({HTML_RENDER_DETAIL: {"title": title, "height": height}});
        let item = self
            .store()
            .insert_html_render(caller, text.trim_end(), detail, &html)
            .map_err(|_| "The page could not be saved.".to_owned())?
            .ok_or("A page can only be shown while the chat's turn is running.")?;
        Ok(json!({
            "htmlRender": {"attachmentId": item.id.to_string(), "title": title, "height": height},
            "message": "Shown to the reader above your reply. Don't mention or describe the \
                        page; reply with only what it doesn't already say.",
        }))
    }

    /// The page `args` names, checked as for publishing, with its local images
    /// copied in and those that could not be read.
    fn page_source(
        &self,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<(String, Vec<String>), String> {
        let full_access = self.chat_runtime_mode(caller) == RuntimeMode::FullAccess;
        let html = match (args["html"].as_str(), args["path"].as_str()) {
            (Some(html), None) if !html.is_empty() => {
                if html.chars().count() > MAX_HTML_ARGUMENT {
                    return Err(format!(
                        "html is over {MAX_HTML_ARGUMENT} characters; write it to a file and pass path."
                    ));
                }
                html.to_owned()
            }
            (None, Some(path)) => {
                if !full_access {
                    return Err(
                        "Pass html instead of path: only full-access chats may pass a path.".into(),
                    );
                }
                read_page(path, self.data_dir())?
            }
            _ => return Err("Pass exactly one of html or path.".into()),
        };
        if let Some(found) = checks::viewport_height_unit(&html) {
            return Err(format!(
                "The page uses a viewport height unit ({found}). The frame grows to fit the \
                 page, so a size that follows the viewport makes it grow again and again. Let \
                 content set the height, or use fixed pixel heights."
            ));
        }
        let (html, missing) = checks::inline_local_images(html, full_access)?;
        if html.len() > MAX_PAGE_BYTES {
            return Err(too_large());
        }
        Ok((html, missing))
    }

    /// The page `caller`'s agent wants to look at with [`HTML_PREVIEW_TOOL`].
    /// Nothing is stored.
    pub fn html_preview_page(
        &self,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<HtmlPreview, String> {
        self.check_agent_call(caller, HTML_PREVIEW_TOOL)?;
        let (page, missing) = self.page_source(caller, args)?;
        let width = args["width"].as_u64().unwrap_or(COLUMN_WIDTH);
        let width = width.clamp(PREVIEW_WIDTHS.0, PREVIEW_WIDTHS.1) as u32;
        let dark = match args["appearance"].as_str() {
            Some("dark") => Some(true),
            Some("light") => Some(false),
            _ => None,
        };
        Ok(HtmlPreview {
            page,
            missing,
            width,
            dark,
        })
    }

    /// The published page of `item`.
    pub fn html_render_page(&self, item: &ItemId) -> crate::Result<Option<String>> {
        Ok(self.store().html_page(item)?)
    }

    /// Gives a session Perihelion's own MCP server, for [`HTML_RENDER_TOOL`], when
    /// nothing has handed it out already.
    pub fn offer_html_render(&self, servers: &mut Vec<perihelion_acp::McpServerSpec>) {
        if let Some(own) = self.builtin_mcp()
            && !servers
                .iter()
                .any(|server| crate::linked::same_server(server, &own))
        {
            servers.push(own);
        }
    }
}

#[cfg(test)]
mod tests;
