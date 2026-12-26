//! A rich preview panel for one file: images, rendered Markdown, offline HTML,
//! native Mermaid diagrams, extracted document text (macOS), bounded tables,
//! and static notebooks. The owner handles the preview’s events.

mod font;
pub(crate) mod offline_html;
mod pdf_find;
mod rich_data;
mod static_svg;
mod zip_directory;

mod native;
pub(crate) use native::{play_video, video_seconds};
#[cfg(target_os = "macos")]
mod wav;
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn sample_wav() -> Vec<u8> {
    wav::fixture()
}
#[cfg(all(test, target_os = "macos"))]
pub(crate) use native::sample_pdf;

use crate::menus::{self, Entry};
use crate::{mermaid, motion::Button};
use std::collections::HashSet;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::SystemTime;

use crate::browser_view::keys::FindInPage;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::ContextMenuExt as _,
    text::TextView,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable as _,
    Image, ImageFormat, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity,
    Window, div, img, prelude::FluentBuilder as _, px, uniform_list,
};

use crate::theme::{self, Palette};
use crate::workspace::scrolls_sideways;

/// Images larger than this are refused instead of decoded.
const IMAGE_CAP: u64 = 16 * 1024 * 1024;
/// Text sources stop at this many bytes...
const TEXT_BYTES: u64 = 128 * 1024;
/// ...or this many lines, whichever comes first.
const TEXT_LINES: usize = 600;
/// Zoom factors the image toolbar steps through (1.0 is actual size).
const ZOOM_STEPS: [f32; 9] = [0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0];
/// How a file is previewed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    Pdf,
    Audio,
    Video,
    Markdown,
    Html,
    Mermaid,
    Document,
    Table,
    Notebook,
    Svg,
    Archive,
    Font,
    Code,
}

/// Picks the preview for `path` from its extension (case-insensitive).
pub fn detect_preview_kind(path: &Path) -> PreviewKind {
    match extension(path).as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => PreviewKind::Image,
        "md" | "markdown" | "mdx" => PreviewKind::Markdown,
        "html" | "htm" => PreviewKind::Html,
        "mmd" | "mermaid" => PreviewKind::Mermaid,
        "pdf" => PreviewKind::Pdf,
        "wav" | "aif" | "aiff" | "mp3" | "aac" | "m4a" | "flac" | "ogg" | "oga" | "opus"
        | "caf" | "weba" => PreviewKind::Audio,
        "mp4" | "m4v" | "mov" | "webm" | "mkv" | "avi" | "mpeg" | "mpg" | "ogv" | "3gp" => {
            PreviewKind::Video
        }
        "docx" | "rtf" | "odt" | "epub" => PreviewKind::Document,
        "csv" | "tsv" => PreviewKind::Table,
        "ipynb" => PreviewKind::Notebook,
        "svg" => PreviewKind::Svg,
        "zip" => PreviewKind::Archive,
        "ttf" | "otf" | "ttc" => PreviewKind::Font,
        _ => PreviewKind::Code,
    }
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// Capped text lines of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TextBody {
    lines: Vec<String>,
    /// The byte or line cap cut the text short.
    truncated: bool,
}

/// What the panel shows for the open file.
#[derive(Clone, Debug)]
enum Content {
    Loading,
    Failed(String),
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Pdf {
        bytes: Arc<Vec<u8>>,
        image: Arc<Image>,
        index: usize,
        count: usize,
        password: native::Password,
    },
    /// A PDF that needs its password; `wrong` after one that did not open it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Locked {
        bytes: Arc<Vec<u8>>,
        wrong: bool,
    },
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Media {
        duration: Option<u64>,
    },
    #[cfg(target_os = "macos")]
    Wav(wav::Wav),
    Image {
        image: Arc<Image>,
        format: &'static str,
        dims: Option<(u32, u32)>,
    },
    Markdown {
        source: SharedString,
        body: TextBody,
    },
    Html(offline_html::Html),
    Mermaid {
        diagram: Result<Arc<mermaid::Scene>, mermaid::Problem>,
        summary: MermaidSummary,
        body: TextBody,
    },
    Document {
        body: Option<TextBody>,
        meta: Vec<(String, String)>,
        note: Option<String>,
    },
    Table(rich_data::Table),
    Notebook(rich_data::Notebook),
    Archive(zip_directory::Archive),
    Font(font::Font),
    Code(TextBody),
}

/// Parsed from an explicitly attached, identity-checked file descriptor.
#[cfg(unix)]
pub(crate) struct AttachmentContent {
    kind: PreviewKind,
    body: Content,
    size: u64,
}

pub struct PreviewView {
    attachment: bool,
    root: PathBuf,
    path: Option<PathBuf>,
    kind: PreviewKind,
    content: Content,
    file_size: Option<u64>,
    /// When the file on show had last changed.
    modified: Option<SystemTime>,
    /// Markdown shows its source instead of the rendered text.
    markdown_source: bool,
    mermaid_source: bool,
    /// The folder of an archive on show, ending in `/`; empty at the top.
    zip_folder: String,
    /// Where a locked PDF's password is typed.
    password: Option<(Entity<InputState>, Subscription)>,
    /// Image zoom factor; `None` fits the image to the panel.
    zoom: Option<f32>,
    /// Result of the last open-in-browser or open-externally action.
    status: Option<String>,
    /// Bumped by every load; older answers are dropped.
    revision: u64,
    pdf_loading: bool,
    find: Option<pdf_find::PdfFind>,
    /// Of the PDF viewer, made when it is first drawn.
    focus: Option<FocusHandle>,
    _load_task: Task<()>,
    #[cfg(target_os = "macos")]
    player: Option<native::WavPlayer>,
    #[cfg(target_os = "macos")]
    player_clock: Option<Task<()>>,
}

impl PreviewView {
    pub fn new(
        root: PathBuf,
        initial_file: Option<PathBuf>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            attachment: false,
            root,
            path: None,
            kind: PreviewKind::Code,
            content: Content::Loading,
            file_size: None,
            modified: None,
            markdown_source: false,
            mermaid_source: false,
            zip_folder: String::new(),
            password: None,
            zoom: None,
            status: None,
            revision: 0,
            pdf_loading: false,
            find: None,
            focus: None,
            _load_task: Task::ready(()),
            #[cfg(target_os = "macos")]
            player: None,
            #[cfg(target_os = "macos")]
            player_clock: None,
        };
        if let Some(path) = initial_file {
            this.open_file(path, cx);
        }
        this
    }

    #[cfg(unix)]
    pub(crate) fn for_attachment(loaded: AttachmentContent) -> Self {
        Self {
            attachment: true,
            root: PathBuf::new(),
            path: None,
            kind: loaded.kind,
            content: loaded.body,
            file_size: Some(loaded.size),
            modified: None,
            markdown_source: true,
            mermaid_source: false,
            zip_folder: String::new(),
            password: None,
            zoom: None,
            status: None,
            revision: 0,
            pdf_loading: false,
            find: None,
            focus: None,
            _load_task: Task::ready(()),
            #[cfg(target_os = "macos")]
            player: None,
            #[cfg(target_os = "macos")]
            player_clock: None,
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn stop_attachment_audio(&mut self, cx: &mut Context<Self>) {
        self.player_clock = None;
        if self.player.take().is_some() {
            cx.notify();
        }
    }

    #[cfg(target_os = "macos")]
    fn toggle_wav(&mut self, cx: &mut Context<Self>) {
        let Content::Wav(wav) = &self.content else {
            return;
        };
        let player = match &self.player {
            Some(player) => player,
            None => {
                let Some(player) = native::WavPlayer::new(&wav.bytes) else {
                    self.status = Some("macOS could not prepare this local WAV.".into());
                    cx.notify();
                    return;
                };
                self.player.insert(player)
            }
        };
        if player.state().2 {
            player.pause();
            self.player_clock = None;
        } else if player.play() {
            self.status = None;
            self.player_clock = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(250))
                        .await;
                    let active = this
                        .update(cx, |this, cx| {
                            cx.notify();
                            this.player.as_ref().is_some_and(|player| player.state().2)
                        })
                        .unwrap_or(false);
                    if !active {
                        break;
                    }
                }
            }));
        } else {
            self.status = Some("macOS could not start playback.".into());
        }
        cx.notify();
    }

    #[cfg(target_os = "macos")]
    fn seek_wav(&mut self, offset: f64, cx: &mut Context<Self>) {
        if let Some(player) = &self.player {
            player.seek(player.state().0 + offset);
            cx.notify();
        }
    }

    pub fn open_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        self.stop_attachment_audio(cx);
        let path = if path.is_relative() {
            self.root.join(path)
        } else {
            path
        };
        let kind = detect_preview_kind(&path);
        self.kind = kind;
        self.path = Some(path.clone());
        self.content = Content::Loading;
        self.file_size = None;
        self.zoom = None;
        self.mermaid_source = false;
        self.zip_folder.clear();
        self.password = None;
        self.status = None;
        self.pdf_loading = false;
        self.find = None;
        self.revision += 1;
        let revision = self.revision;
        let (text, added) = (cx.text_system().clone(), font::added(cx));
        self._load_task = cx.spawn(async move |this, cx| {
            let (modified, (size, content)) = cx
                .background_spawn(async move {
                    let modified = modified(&path);
                    let (size, mut content) = load(&path, kind);
                    if let Content::Font(font) = &mut content {
                        font::register(font, &text, &added);
                    }
                    (modified, (size, content))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision == revision {
                    this.modified = modified;
                    this.file_size = Some(size);
                    this.content = content;
                    cx.notify();
                }
            });
        });
        cx.notify();
    }

    /// Reads the file again if it changed on disk since it was read.
    pub(crate) fn reload_if_changed(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let revision = self.revision;
        cx.spawn(async move |this, cx| {
            let file = path.clone();
            let now = cx.background_spawn(async move { modified(&file) }).await;
            let _ = this.update(cx, |this, cx| {
                // A read that is still running gets the new text by itself.
                let read = !matches!(this.content, Content::Loading);
                if this.revision == revision && read && this.modified != now {
                    this.open_file(path, cx);
                }
            });
        })
        .detach();
    }

    /// Opens the file with the system handler and reports the outcome in the toolbar.
    fn open_system(&mut self, label: &'static str, cx: &mut Context<Self>) {
        // An old toolbar callback must not hand off a newly-opened HTML file.
        if matches!(self.kind, PreviewKind::Html | PreviewKind::Mermaid) {
            return;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        self.run_open(label, move || Ok(path), cx);
    }

    /// Runs `target` then the system opener on the background executor.
    fn run_open(
        &mut self,
        done: &'static str,
        target: impl FnOnce() -> Result<PathBuf, String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.status = Some("Opening\u{2026}".to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { target().and_then(|path| open_path(&path)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.status = Some(match result {
                    Ok(()) => done.to_string(),
                    Err(error) => format!("Can't open: {error}"),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn zoom_by(&mut self, up: bool, cx: &mut Context<Self>) {
        self.zoom = Some(step_zoom(self.zoom, up));
        cx.notify();
    }

    /// The per-kind action row: zoom, Markdown mode, browser hand-offs and file facts.
    fn render_toolbar(&self, palette: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        // Only the controls of the content: the rest is in the file surface's header.
        let controls = match &self.content {
            Content::Pdf { .. } | Content::Media { .. } | Content::Image { .. } => true,
            #[cfg(target_os = "macos")]
            Content::Wav(_) => true,
            _ => false,
        };
        if !self.attachment && !controls {
            return None;
        }
        let mut bar = h_flex()
            .items_center()
            // Beside the tree the pane is narrow: the last controls go below.
            .flex_wrap()
            .gap_2()
            .min_h(theme::layout::subbar_h())
            .px_4()
            .py_1()
            .flex_none()
            .border_b_1()
            .border_color(cx.theme().border);
        let facts = self.facts();
        match &self.content {
            Content::Pdf { index, count, .. } => {
                bar = bar
                    .child(
                        Button::new("pdf-previous")
                            .small()
                            .ghost()
                            .label("Previous")
                            .disabled(self.pdf_loading || *index <= 1)
                            .on_click(cx.listener(|this, _, _, cx| this.pdf_step(false, cx))),
                    )
                    .child(div().text_sm().child(format!("Page {index} of {count}")))
                    .child(
                        Button::new("pdf-next")
                            .small()
                            .ghost()
                            .label("Next")
                            .disabled(self.pdf_loading || index >= count)
                            .on_click(cx.listener(|this, _, _, cx| this.pdf_step(true, cx))),
                    );
            }
            #[cfg(target_os = "macos")]
            Content::Wav(wav) => {
                let (position, duration, playing) = self
                    .player
                    .as_ref()
                    .map_or((0., wav.duration, false), native::WavPlayer::state);
                let clock = |seconds: f64| {
                    let seconds = seconds.max(0.) as u64;
                    format!("{}:{:02}", seconds / 60, seconds % 60)
                };
                bar = bar
                    .child(
                        Button::new("attachment-wav-toggle")
                            .small()
                            .primary()
                            .label(if playing { "Pause" } else { "Play WAV" })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_wav(cx))),
                    )
                    .child(
                        Button::new("attachment-wav-back")
                            .small()
                            .ghost()
                            .label("−5 s")
                            .accessibility_label("Skip backward five seconds")
                            .disabled(self.player.is_none() || position <= 0.)
                            .on_click(cx.listener(|this, _, _, cx| this.seek_wav(-5., cx))),
                    )
                    .child(div().text_sm().child(format!(
                        "{} / {}",
                        clock(position),
                        clock(duration)
                    )))
                    .child(
                        Button::new("attachment-wav-forward")
                            .small()
                            .ghost()
                            .label("+5 s")
                            .accessibility_label("Skip forward five seconds")
                            .disabled(self.player.is_none() || position >= duration)
                            .on_click(cx.listener(|this, _, _, cx| this.seek_wav(5., cx))),
                    );
            }
            Content::Media { .. } => {
                bar = bar.child(
                    Button::new("preview-play")
                        .small()
                        .primary()
                        .icon(IconName::Play)
                        .label("Play in Perihelion")
                        .on_click(cx.listener(|this, _, window, cx| this.play_media(window, cx))),
                );
            }
            Content::Image { dims, .. } => {
                let sized = dims.is_some();
                let level = match self.zoom {
                    Some(zoom) => format!("{}%", (zoom * 100.).round()),
                    None => "Fit".to_string(),
                };
                bar = bar
                    .child(
                        Button::new("preview-zoom-out")
                            .ghost()
                            .small()
                            .icon(IconName::ZoomOut)
                            .tooltip("Zoom out")
                            .disabled(!sized)
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_by(false, cx))),
                    )
                    .child(
                        div()
                            .w(px(44.))
                            .text_center()
                            .text_xs()
                            .text_color(palette.text_secondary)
                            .child(level),
                    )
                    .child(
                        Button::new("preview-zoom-in")
                            .ghost()
                            .small()
                            .icon(IconName::ZoomIn)
                            .tooltip("Zoom in")
                            .disabled(!sized)
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_by(true, cx))),
                    )
                    .child(
                        Button::new("preview-zoom-fit")
                            .ghost()
                            .small()
                            .icon(IconName::Maximize2)
                            .label("Fit")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.zoom = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("preview-zoom-actual")
                            .ghost()
                            .small()
                            .label("100%")
                            .disabled(!sized)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.zoom = Some(1.0);
                                cx.notify();
                            })),
                    );
            }
            Content::Markdown { .. } => {
                let source = self.markdown_source;
                let mode = |id: &'static str, label: &'static str, active: bool| {
                    let button = Button::new(id).small().label(label);
                    if active {
                        button.primary()
                    } else {
                        button.ghost()
                    }
                };
                bar =
                    bar.child(mode("preview-md-rendered", "Rendered", !source).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.markdown_source = false;
                            cx.notify();
                        }),
                    ))
                    .child(
                        mode("preview-md-source", "Source", source).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.markdown_source = true;
                                cx.notify();
                            },
                        )),
                    );
            }
            Content::Mermaid { diagram: Ok(_), .. } => {
                let is_source = self.mermaid_source;
                let mode = |id: &'static str, label: &'static str, active: bool| {
                    let button = Button::new(id).small().label(label);
                    if active {
                        button.primary()
                    } else {
                        button.ghost()
                    }
                };
                bar = bar
                    .child(
                        mode("preview-mermaid-rendered", "Diagram", !is_source).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.mermaid_source = false;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        mode("preview-mermaid-source", "Source", is_source).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.mermaid_source = true;
                                cx.notify();
                            },
                        )),
                    );
            }
            Content::Mermaid {
                diagram: Err(_), ..
            } => {}
            Content::Document { .. } => {
                bar = bar.child(
                    Button::new("preview-document-open")
                        .primary()
                        .small()
                        .icon(IconName::ExternalLink)
                        .label("Open in Preview.app")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_system("Opened in Preview.app", cx)
                        })),
                );
            }
            Content::Html(_)
            | Content::Table(_)
            | Content::Notebook(_)
            | Content::Archive(_)
            | Content::Font(_)
            | Content::Code(_)
            | Content::Locked { .. }
            | Content::Loading
            | Content::Failed(_) => {}
        }
        let status = self.status.clone();
        let has_buttons = !matches!(
            self.content,
            Content::Html(_)
                | Content::Table(_)
                | Content::Notebook(_)
                | Content::Archive(_)
                | Content::Code(_)
                | Content::Loading
                | Content::Failed(_)
        );
        if !has_buttons && facts.is_none() && status.is_none() {
            return None;
        }
        Some(
            bar.child(div().flex_1())
                .when_some(status, |this, status| {
                    this.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(palette.accent)
                            .child(status),
                    )
                })
                .when_some(facts, |this, facts| {
                    this.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(palette.text_faint)
                            .child(facts),
                    )
                })
                .into_any_element(),
        )
    }

    /// Size, dimensions and line count for the toolbar's right edge.
    fn facts(&self) -> Option<String> {
        let mut parts = Vec::new();
        match &self.content {
            Content::Media { duration: Some(s) } => parts.push(format!("{}:{:02}", s / 60, s % 60)),
            Content::Media { .. } | Content::Pdf { .. } => {}
            #[cfg(target_os = "macos")]
            Content::Wav(_) => {}
            Content::Image { format, dims, .. } => {
                parts.push((*format).to_string());
                if let Some((w, h)) = dims {
                    parts.push(format!("{w}\u{d7}{h}"));
                }
            }
            Content::Markdown { body, .. }
            | Content::Mermaid { body, .. }
            | Content::Code(body) => parts.push(line_count(body)),
            Content::Table(table) => {
                parts.push(format!(
                    "{} rows · {} columns",
                    table.rows.len(),
                    table.columns
                ));
            }
            Content::Notebook(notebook) => parts.push(format!("{} cells", notebook.total_cells)),
            Content::Archive(archive) => parts.push(format!("{} entries", archive.total)),
            Content::Html(_)
            | Content::Document { .. }
            | Content::Font(_)
            | Content::Locked { .. }
            | Content::Loading
            | Content::Failed(_) => {}
        }
        if !matches!(self.content, Content::Loading | Content::Failed(_)) {
            parts.extend(self.file_size.map(human_size));
        }
        (!parts.is_empty()).then(|| parts.join(" \u{b7} "))
    }

    fn render_body(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::base::TestSupportExt as _;
        let mono = cx.theme().mono_font_family.clone();
        match &self.content {
            Content::Loading => centered("Loading\u{2026}", palette),
            Content::Failed(error) => div()
                .id("attachment-viewer-load-error")
                .test_support()
                .size_full()
                .child(centered(&format!("Can't preview file: {error}"), palette))
                .into_any_element(),
            Content::Pdf { image, .. } => div()
                .id("preview-pdf-rendered")
                .test_support()
                .size_full()
                .p_4()
                .child(img(image.clone()).size_full())
                .into_any_element(),
            #[cfg(target_os = "macos")]
            Content::Wav(_) => centered(
                "16-bit PCM WAV · Plays locally only when you choose Play WAV.",
                palette,
            ),
            Content::Media { .. } => centered(
                "Play this local file in Perihelion to watch, listen, or seek.",
                palette,
            ),
            Content::Image { image, dims, .. } => match (self.zoom, dims) {
                (Some(zoom), Some((w, h))) => h_flex()
                    .min_w_full()
                    .min_h_full()
                    .p_6()
                    .child(
                        img(image.clone())
                            .w(px(*w as f32 * zoom))
                            .h(px(*h as f32 * zoom))
                            .flex_none()
                            .m_auto(),
                    )
                    .into_any_element(),
                _ => div()
                    .size_full()
                    .p_6()
                    .child(img(image.clone()).size_full())
                    .into_any_element(),
            },
            Content::Markdown { source, body } => {
                if self.markdown_source {
                    render_lines(body, palette, mono)
                } else {
                    let owner = cx.weak_entity();
                    v_flex()
                        .id("preview-markdown-body")
                        .test_support()
                        .p_6()
                        .child(
                            TextView::markdown(
                                "preview-markdown",
                                match crate::math::shown(source, cx) {
                                    // Not a copy of the whole file each frame.
                                    std::borrow::Cow::Borrowed(_) => source.clone(),
                                    std::borrow::Cow::Owned(hidden) => hidden.into(),
                                },
                            )
                            .markdown_extensions(crate::math::extend(Default::default()))
                            .selectable(true)
                            .on_link_click(move |url, _, _, cx| {
                                if let Err(reason) = crate::links::open_url(url, cx) {
                                    let _ = owner.update(cx, |this, cx| {
                                        this.status = Some(reason);
                                        cx.notify();
                                    });
                                }
                            }),
                        )
                        .when(body.truncated, |this| this.child(truncated_note(palette)))
                        .into_any_element()
                }
            }
            Content::Html(html) => html.render(palette, cx),
            Content::Code(body) => div()
                .id("preview-code-lines")
                .test_support()
                .child(render_lines(body, palette, mono))
                .into_any_element(),
            Content::Mermaid {
                diagram,
                summary,
                body,
            } => match diagram {
                Ok(scene) if !self.mermaid_source => mermaid::render(scene, palette),
                Ok(_) => div()
                    .id("preview-mermaid-source-body")
                    .test_support()
                    .child(render_lines(body, palette, mono))
                    .into_any_element(),
                Err(reason) => v_flex()
                    .child(
                        v_flex()
                            .id("preview-mermaid-unsupported")
                            .test_support()
                            .mx_4()
                            .mt_4()
                            .p_4()
                            .gap_1p5()
                            .rounded(cx.theme().radius)
                            .bg(palette.surface)
                            .child(div().text_sm().font_medium().child("Source only"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.text_secondary)
                                    .child(format!("{reason} {}", summary.describe())),
                            ),
                    )
                    .child(render_lines(body, palette, mono))
                    .into_any_element(),
            },
            Content::Table(table) => rich_data::render_table(table, palette, mono, cx),
            Content::Notebook(notebook) => rich_data::render_notebook(notebook, palette, mono, cx),
            Content::Font(font) => font::render(font, palette),
            Content::Locked { wrong, .. } => self.render_locked(*wrong, palette, cx),
            Content::Archive(archive) => {
                render_archive(archive, &self.zip_folder, palette, mono, cx)
            }
            Content::Document { body, meta, note } => v_flex()
                .p_6()
                .gap_3()
                .when(!meta.is_empty(), |this| {
                    this.child(v_flex().gap_1().children(meta.iter().map(|(key, value)| {
                        h_flex()
                            .gap_3()
                            .text_xs()
                            .child(
                                div()
                                    .w(px(96.))
                                    .flex_none()
                                    .text_color(palette.text_faint)
                                    .child(key.clone()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_color(palette.text_secondary)
                                    .child(value.clone()),
                            )
                    })))
                })
                .when_some(note.clone(), |this, note| {
                    this.child(
                        div()
                            .p_2()
                            .rounded(cx.theme().radius)
                            .bg(palette.warning_surface)
                            .text_xs()
                            .text_color(palette.warning)
                            .child(note),
                    )
                })
                .when_some(body.clone(), |this, body| {
                    this.child(
                        v_flex()
                            .gap_1()
                            .children(body.lines.iter().map(|line| {
                                div().text_sm().child(SharedString::from(line.clone()))
                            }))
                            .when(body.truncated, |this| this.child(truncated_note(palette))),
                    )
                })
                .into_any_element(),
        }
    }
}

impl PreviewView {
    fn render_locked(&self, wrong: bool, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::base::TestSupportExt as _;
        v_flex()
            .id("preview-pdf-locked")
            .test_support()
            .items_center()
            .p_6()
            .gap_2()
            .text_sm()
            .child("This PDF needs a password.")
            .when(wrong, |this| {
                this.child(
                    div()
                        .text_color(palette.warning)
                        .child("That password did not open it."),
                )
            })
            .children(self.password.as_ref().map(|(input, _)| {
                let typed = input.clone();
                h_flex()
                    .gap_2()
                    .child(div().w(px(220.)).child(Input::new(input).small()))
                    .child(
                        Button::new("preview-pdf-unlock")
                            .primary()
                            .small()
                            .label("Unlock")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let typed = typed.read(cx).value().to_string();
                                this.unlock_pdf(&typed, cx)
                            })),
                    )
            }))
            .into_any_element()
    }
}

impl PreviewView {
    /// T3 Code's menu of a picture or video, with the rows that apply here.
    fn media_entries(&self, owner: &WeakEntity<Self>) -> Vec<Entry> {
        let file =
            |label: &'static str, path: &Path, run: fn(&mut Self, PathBuf, &mut Context<Self>)| {
                let (owner, path) = (owner.clone(), path.to_owned());
                Entry::new(label).run(move |_, cx| {
                    let _ = owner.update(cx, |this, cx| run(this, path.clone(), cx));
                })
            };
        let path = self.path.as_deref().filter(|_| !self.attachment);
        let mut rows = Vec::new();
        if let Some(path) = path {
            rows.push(Entry::copy("Copy full path", path.display().to_string()));
            if let Ok(relative) = path.strip_prefix(&self.root) {
                rows.push(Entry::copy(
                    "Copy relative path",
                    relative.display().to_string(),
                ));
            }
            let save = match self.kind {
                PreviewKind::Image | PreviewKind::Svg => Some("Save image"),
                PreviewKind::Video => Some("Save video"),
                _ => None,
            };
            rows.extend(save.map(|label| file(label, path, Self::save_copy)));
        }
        if let Content::Image { image, .. } = &self.content {
            let image = image.clone();
            rows.push(
                Entry::new("Copy image")
                    .run(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_image(&image))),
            );
        }
        rows.extend(path.map(|path| file("Copy file", path, Self::copy_file)));
        rows
    }

    fn save_copy(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let saved = crate::file_clipboard::save_copy(path, &self.root, cx);
        cx.spawn(async move |this, cx| {
            if let Err(error) = saved.await {
                let _ = this.update(cx, |this, cx| {
                    this.status = Some(error);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn copy_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let copied = crate::file_clipboard::copy_file(path, cx);
        cx.spawn(async move |this, cx| {
            if let Err(error) = copied.await {
                let _ = this.update(cx, |this, cx| {
                    this.status = Some(format!("Can't copy the file: {error}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

impl Render for PreviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if matches!(self.content, Content::Locked { .. }) && self.password.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Password")
                    .masked(true)
            });
            let entered = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let typed = input.read(cx).value().to_string();
                    this.unlock_pdf(&typed, cx)
                }
            });
            self.password = Some((input, entered));
        }
        let palette = theme::palette(cx);
        let toolbar = self.render_toolbar(palette, cx);
        let body = self.render_body(palette, cx);
        let preview = div()
            .id("preview-body")
            .flex_1()
            .min_h_0()
            .overflow_scroll()
            .on_scroll(scrolls_sideways)
            .child(body);
        // An attachment has no file on disk, so only its picture can be copied.
        let media = match self.content {
            Content::Image { .. } => true,
            Content::Media { .. } | Content::Pdf { .. } => !self.attachment && self.path.is_some(),
            _ => false,
        };
        let preview = if media {
            let owner = cx.weak_entity();
            preview
                .context_menu(move |menu, window, cx| {
                    let Some(entries) = owner
                        .upgrade()
                        .map(|this| this.read(cx).media_entries(&owner))
                    else {
                        return menu;
                    };
                    menus::fill(menu, &entries, window, cx)
                })
                .into_any_element()
        } else {
            preview.into_any_element()
        };
        let preview = if matches!(self.content, Content::Pdf { .. }) {
            self.find_pane(preview, cx)
        } else {
            preview
        };
        v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .children(toolbar)
            .child(preview)
    }
}

/// One folder of an archive at a time, from its names alone.
fn render_archive(
    archive: &zip_directory::Archive,
    folder: &str,
    palette: Palette,
    mono: SharedString,
    cx: &mut Context<PreviewView>,
) -> AnyElement {
    use gpui_kit::base::TestSupportExt as _;
    let border = cx.theme().border;
    let (folders, files) = zip_directory::children(&archive.entries, folder);
    // Rows are a folder's name, or a file's place in the archive's list.
    let rows: Vec<Result<usize, String>> = folders
        .into_iter()
        .map(|name| Err(name.to_string()))
        .chain(files.into_iter().filter_map(|file| {
            let at = archive
                .entries
                .iter()
                .position(|entry| std::ptr::eq(entry, file))?;
            Some(Ok(at))
        }))
        .collect();
    let size_cell = move |text: String| {
        div()
            .w(px(80.))
            .flex_none()
            .text_right()
            .text_color(palette.text_secondary)
            .child(text)
    };
    let parent = folder
        .trim_end_matches('/')
        .rsplit_once('/')
        .map_or(String::new(), |(parent, _)| format!("{parent}/"));
    let inside = folder.to_string();
    let count = rows.len();
    let list = uniform_list(
        "preview-archive-rows",
        count,
        cx.processor(
            move |this: &mut PreviewView, range: std::ops::Range<usize>, _, cx| {
                let Content::Archive(archive) = &this.content else {
                    return Vec::new();
                };
                range
                    .filter_map(|ix| Some((ix, rows.get(ix)?)))
                    .map(|(ix, row)| {
                        let base = h_flex()
                            .id(("preview-archive-row", ix))
                            .w_full()
                            .gap_2()
                            .px_3()
                            .py_1()
                            .border_b_1()
                            .border_color(border);
                        let name = |name: String| {
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono.clone())
                                .child(name)
                        };
                        match row {
                            Err(folder) => {
                                let target = format!("{inside}{folder}/");
                                base.cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.zip_folder = target.clone();
                                        cx.notify();
                                    }))
                                    .child(name(format!("{folder}/")))
                            }
                            Ok(at) => {
                                let entry = &archive.entries[*at];
                                let shown = entry.name.strip_prefix(&inside).unwrap_or(&entry.name);
                                base.child(name(shown.to_string()))
                                    .when(entry.encrypted, |row| {
                                        row.child(
                                            div().text_color(palette.warning).child("Encrypted"),
                                        )
                                    })
                                    .child(size_cell(human_size(u64::from(entry.packed))))
                                    .child(size_cell(human_size(u64::from(entry.unpacked))))
                            }
                        }
                    })
                    .collect()
            },
        ),
    )
    .flex_1()
    .min_h_0();
    v_flex()
        .id("preview-archive-list")
        .test_support()
        .size_full()
        .text_xs()
        .child(
            div()
                .flex_none()
                .px_3()
                .py_1()
                .text_color(palette.text_secondary)
                .child("ZIP directory · contents aren’t opened or extracted"),
        )
        .when(archive.entries.is_empty(), |this| {
            this.child(div().px_3().child("This archive is empty."))
        })
        .when(archive.total > archive.entries.len(), |this| {
            this.child(div().px_3().text_color(palette.warning).child(format!(
                "Showing the first {} of {} entries.",
                archive.entries.len(),
                archive.total
            )))
        })
        .when(!folder.is_empty(), |this| {
            this.child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .px_3()
                    .child(
                        Button::new("preview-archive-up")
                            .ghost()
                            .xsmall()
                            .label("Up")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.zip_folder = parent.clone();
                                cx.notify();
                            })),
                    )
                    .child(div().truncate().child(folder.to_string())),
            )
        })
        .child(list)
        .into_any_element()
}

fn centered(text: &str, palette: Palette) -> AnyElement {
    div()
        .p_4()
        .text_sm()
        .text_color(palette.text_faint)
        .child(text.to_string())
        .into_any_element()
}

fn truncated_note(palette: Palette) -> AnyElement {
    div()
        .pt_2()
        .text_xs()
        .text_color(palette.text_faint)
        .child("Preview truncated")
        .into_any_element()
}

/// Monospace lines with a line-number gutter.
fn render_lines(body: &TextBody, palette: Palette, mono: SharedString) -> AnyElement {
    let width = body.lines.len().to_string().len();
    v_flex()
        .p_4()
        .text_xs()
        .font_family(mono)
        .children(body.lines.iter().enumerate().map(|(i, line)| {
            h_flex()
                .gap_3()
                .child(
                    div()
                        .flex_none()
                        .w(px(8. * width as f32))
                        .text_right()
                        .text_color(palette.text_faint)
                        .child(format!("{}", i + 1)),
                )
                .child(div().child(SharedString::from(line.clone())))
        }))
        .when(body.truncated, |this| this.child(truncated_note(palette)))
        .into_any_element()
}

fn line_count(body: &TextBody) -> String {
    let more = if body.truncated { "+" } else { "" };
    format!("{}{more} lines", body.lines.len())
}

/// The next zoom factor above (or below) `current`; no zoom counts as 1.0.
fn step_zoom(current: Option<f32>, up: bool) -> f32 {
    let current = current.unwrap_or(1.0);
    if up {
        ZOOM_STEPS
            .iter()
            .copied()
            .find(|step| *step > current + 0.001)
            .unwrap_or(ZOOM_STEPS[ZOOM_STEPS.len() - 1])
    } else {
        ZOOM_STEPS
            .iter()
            .rev()
            .copied()
            .find(|step| *step < current - 0.001)
            .unwrap_or(ZOOM_STEPS[0])
    }
}

fn human_size(bytes: u64) -> String {
    const K: f64 = 1024.;
    let value = bytes as f64;
    if value < K {
        format!("{bytes} B")
    } else if value < K * K {
        format!("{:.1} KB", value / K)
    } else {
        format!("{:.1} MB", value / (K * K))
    }
}

// ---------------------------------------------------------------------------
// Loading (runs on the background executor)
// ---------------------------------------------------------------------------

/// Reads `path` for `kind`; returns the file size and what to show.
fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
}

fn load(path: &Path, kind: PreviewKind) -> (u64, Content) {
    let size = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(_) => return (0, Content::Failed("Not a regular file".to_string())),
        Err(error) => return (0, Content::Failed(error.to_string())),
    };
    let content = match kind {
        PreviewKind::Audio | PreviewKind::Video => native::load(path, kind),
        PreviewKind::Image => load_image(path, size),
        PreviewKind::Document => Ok(load_document(path)),
        _ => File::open(path)
            .map_err(|error| error.to_string())
            .and_then(|file| load_bound(file, path, kind, false)),
    };
    (size, content.unwrap_or_else(Content::Failed))
}

#[cfg(unix)]
pub(crate) fn attachment_kind(path: &Path) -> Option<PreviewKind> {
    match detect_preview_kind(path) {
        #[cfg(target_os = "macos")]
        PreviewKind::Audio if extension(path) == "wav" => Some(PreviewKind::Audio),
        PreviewKind::Image
        | PreviewKind::Audio
        | PreviewKind::Video
        | PreviewKind::Document
        | PreviewKind::Font => None,
        kind => Some(kind),
    }
}

/// Only the verified descriptor can supply bytes. `name` selects a format
/// and is never reopened or passed to an external system handler.
#[cfg(unix)]
pub(crate) fn load_attachment(
    file: File,
    name: &Path,
    kind: PreviewKind,
    size: u64,
) -> AttachmentContent {
    let body = load_bound(file, name, kind, true).unwrap_or_else(Content::Failed);
    AttachmentContent { kind, body, size }
}

fn load_bound(
    file: File,
    name: &Path,
    kind: PreviewKind,
    attachment: bool,
) -> Result<Content, String> {
    match kind {
        PreviewKind::Pdf => native::pdf_from(file),
        #[cfg(target_os = "macos")]
        PreviewKind::Audio if attachment && extension(name) == "wav" => {
            wav::load(file).map(Content::Wav)
        }
        // Never resolve images or links from attached Markdown. Keep attached
        // Mermaid inert, too: its rich viewer would stack another chat modal.
        PreviewKind::Markdown | PreviewKind::Mermaid if attachment => {
            read_text(file).map(|(text, cut)| Content::Code(text_body(&text, cut)))
        }
        PreviewKind::Markdown => read_text(file).map(|(text, cut)| Content::Markdown {
            body: text_body(&text, cut),
            source: text.into(),
        }),
        PreviewKind::Html => {
            read_text(file).map(|(text, cut)| Content::Html(offline_html::parse(&text, cut)))
        }
        PreviewKind::Mermaid => read_text(file).map(|(text, cut)| Content::Mermaid {
            diagram: mermaid::compile(&text, cut),
            summary: mermaid_summary(&text),
            body: text_body(&text, cut),
        }),
        PreviewKind::Table => {
            rich_data::load_table_from(file, if extension(name) == "tsv" { '\t' } else { ',' })
                .map(Content::Table)
        }
        PreviewKind::Notebook => rich_data::load_notebook_from(file).map(Content::Notebook),
        PreviewKind::Svg => static_svg::load(file).map(|(image, dims)| Content::Image {
            image,
            format: "Static SVG",
            dims: Some(dims),
        }),
        PreviewKind::Archive => zip_directory::load(file).map(Content::Archive),
        PreviewKind::Font => font::load(file).map(Content::Font),
        PreviewKind::Code => {
            read_text(file).map(|(text, cut)| Content::Code(text_body(&text, cut)))
        }
        _ => Err("This file type needs a separate viewer.".into()),
    }
}

/// Up to [`TEXT_BYTES`] from the opened file as text.
fn read_text(file: File) -> Result<(String, bool), String> {
    let total = file.metadata().map_err(|e| e.to_string())?.len();
    let mut buf = Vec::new();
    file.take(TEXT_BYTES)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.contains(&0) {
        return Err("Binary file".to_string());
    }
    Ok((
        String::from_utf8_lossy(&buf).into_owned(),
        total > TEXT_BYTES,
    ))
}

fn text_body(text: &str, cut: bool) -> TextBody {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let truncated = cut || lines.len() > TEXT_LINES;
    lines.truncate(TEXT_LINES);
    TextBody { lines, truncated }
}

fn image_format(ext: &str) -> Option<(ImageFormat, &'static str)> {
    match ext {
        "png" => Some((ImageFormat::Png, "PNG")),
        "jpg" | "jpeg" => Some((ImageFormat::Jpeg, "JPEG")),
        "gif" => Some((ImageFormat::Gif, "GIF")),
        "webp" => Some((ImageFormat::Webp, "WebP")),
        "bmp" => Some((ImageFormat::Bmp, "BMP")),
        _ => None,
    }
}

fn load_image(path: &Path, size: u64) -> Result<Content, String> {
    let (format, label) = image_format(&extension(path)).ok_or("Unsupported image type")?;
    if size > IMAGE_CAP {
        return Err(format!(
            "Image is {} (limit {})",
            human_size(size),
            human_size(IMAGE_CAP)
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(IMAGE_CAP).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    Ok(Content::Image {
        dims: image_dimensions(&bytes),
        image: Arc::new(Image::from_bytes(format, bytes)),
        format: label,
    })
}

/// Pixel size read from the file header, so the zoom controls can show real sizes.
fn image_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    let be16 = |i: usize| u16::from_be_bytes([b[i], b[i + 1]]) as u32;
    let le16 = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]) as u32;
    let le24 = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], 0]);
    let le32 = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let dims = if b.starts_with(b"\x89PNG\r\n\x1a\n") && b.len() >= 24 {
        let be32 = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        Some((be32(16), be32(20)))
    } else if (b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a")) && b.len() >= 10 {
        Some((le16(6), le16(8)))
    } else if b.starts_with(b"BM") && b.len() >= 26 {
        // BMP height is negative for top-down bitmaps.
        Some((le32(18), (le32(22) as i32).unsigned_abs()))
    } else if b.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2;
        let mut found = None;
        while i + 4 <= b.len() {
            if b[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = b[i + 1];
            if marker == 0xFF {
                i += 1;
            } else if marker == 0x00 || marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
                i += 2;
            } else {
                // Start-of-frame markers carry the size; DHT, JPG and DAC do not.
                if (0xC0..=0xCF).contains(&marker)
                    && !matches!(marker, 0xC4 | 0xC8 | 0xCC)
                    && i + 9 <= b.len()
                {
                    found = Some((be16(i + 7), be16(i + 5)));
                    break;
                }
                i += 2 + be16(i + 2) as usize;
            }
        }
        found
    } else if b.len() >= 30 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        match &b[12..16] {
            b"VP8 " => Some((le16(26) & 0x3fff, le16(28) & 0x3fff)),
            b"VP8L" => {
                let bits = le32(21);
                Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
            }
            b"VP8X" => Some((le24(24) + 1, le24(27) + 1)),
            _ => None,
        }
    } else {
        None
    };
    dims.filter(|(w, h)| *w > 0 && *h > 0)
}

/// Documents: `textutil` text for formats it reads, Spotlight metadata for all.
/// Anything unavailable degrades to a note; the Preview.app button still works.
fn load_document(path: &Path) -> Content {
    if !cfg!(target_os = "macos") {
        return Content::Document {
            body: None,
            meta: Vec::new(),
            note: Some("Text extraction needs macOS. Use Open externally.".to_string()),
        };
    }
    let ext = extension(path);
    let mut note = None;
    let mut body = None;
    if matches!(ext.as_str(), "docx" | "rtf" | "odt") {
        match extract_text(path) {
            Ok((text, cut)) => body = Some(text_body(&text, cut)),
            Err(error) => note = Some(format!("Couldn't extract text: {error}")),
        }
    } else {
        note = Some(format!(
            "No text extractor for .{ext} files. Open in Preview.app to read it."
        ));
    }
    Content::Document {
        body,
        meta: spotlight_metadata(path),
        note,
    }
}

/// `textutil` plain text of `path`, cut to [`TEXT_BYTES`]; the flag says it was cut.
fn extract_text(path: &Path) -> Result<(String, bool), String> {
    let output = Command::new("textutil")
        .args(["-convert", "txt", "-stdout"])
        .arg(path)
        .output()
        .map_err(|e| format!("textutil unavailable ({e})"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    let cut = text.len() as u64 > TEXT_BYTES;
    if cut {
        let mut end = TEXT_BYTES as usize;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    Ok((text, cut))
}

fn spotlight_metadata(path: &Path) -> Vec<(String, String)> {
    let mut command = Command::new("mdls");
    for name in [
        "kMDItemKind",
        "kMDItemTitle",
        "kMDItemAuthors",
        "kMDItemNumberOfPages",
        "kMDItemContentModificationDate",
    ] {
        command.args(["-name", name]);
    }
    match command.arg(path).output() {
        Ok(output) if output.status.success() => {
            parse_mdls(&String::from_utf8_lossy(&output.stdout))
        }
        _ => Vec::new(),
    }
}

/// Turns `mdls` output (`key = value`, arrays as `(` ... `)`) into label/value rows.
fn parse_mdls(output: &str) -> Vec<(String, String)> {
    let unquote = |s: &str| s.trim().trim_matches('"').to_string();
    let mut rows = Vec::new();
    let mut lines = output.lines();
    while let Some(line) = lines.next() {
        let Some((key, value)) = line.split_once(" = ") else {
            continue;
        };
        let label = match key.trim().trim_start_matches("kMDItem") {
            "NumberOfPages" => "Pages",
            "ContentModificationDate" => "Modified",
            other => other,
        }
        .to_string();
        let value = if value.trim() == "(" {
            let mut items = Vec::new();
            for item in lines.by_ref() {
                let item = item.trim();
                if item == ")" {
                    break;
                }
                items.push(unquote(item.trim_end_matches(',')));
            }
            items.join(", ")
        } else {
            unquote(value)
        };
        if !value.is_empty() && value != "(null)" {
            rows.push((label, value));
        }
    }
    rows
}

// ---------------------------------------------------------------------------
// Opening in other apps
// ---------------------------------------------------------------------------

/// Hands `path` to the system opener (`open` on macOS) and waits for it to return.
fn open_path(path: &Path) -> Result<(), String> {
    let mut command = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(target_os = "windows") {
        let mut command = Command::new("cmd");
        command.args(["/C", "start", ""]);
        command
    } else {
        Command::new("xdg-open")
    };
    let status = command.arg(path).status().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("opener exited with {status}"))
    }
}

// ---------------------------------------------------------------------------
// Mermaid summary
// ---------------------------------------------------------------------------

/// A quick read of a Mermaid source: diagram type and, where cheap to count, its size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MermaidSummary {
    /// Friendly diagram name, `Unknown` when the header isn't recognised.
    pub diagram: String,
    /// Distinct nodes (flowchart, state) or participants (sequence).
    pub nodes: Option<usize>,
    /// Edges, transitions or messages.
    pub edges: Option<usize>,
    /// Non-blank, non-comment lines after the header.
    pub statements: usize,
}

impl MermaidSummary {
    pub fn describe(&self) -> String {
        let mut parts = vec![self.diagram.clone()];
        parts.extend(self.nodes.map(|n| format!("{n} nodes")));
        parts.extend(self.edges.map(|n| format!("{n} edges")));
        parts.push(format!("{} statements", self.statements));
        parts.join(" \u{b7} ")
    }
}

fn diagram_name(token: &str) -> Option<&'static str> {
    Some(match token.to_lowercase().as_str() {
        "flowchart" | "graph" | "flowchart-elk" => "Flowchart",
        "sequencediagram" => "Sequence diagram",
        "classdiagram" | "classdiagram-v2" => "Class diagram",
        "statediagram" | "statediagram-v2" => "State diagram",
        "erdiagram" => "ER diagram",
        "gantt" => "Gantt chart",
        "pie" => "Pie chart",
        "journey" => "User journey",
        "gitgraph" => "Git graph",
        "mindmap" => "Mind map",
        "timeline" => "Timeline",
        "quadrantchart" => "Quadrant chart",
        "requirementdiagram" => "Requirement diagram",
        "c4context" | "c4container" | "c4component" | "c4dynamic" | "c4deployment" => "C4 diagram",
        "sankey-beta" => "Sankey diagram",
        "xychart-beta" => "XY chart",
        "block-beta" => "Block diagram",
        "architecture-beta" => "Architecture diagram",
        "kanban" => "Kanban board",
        "packet-beta" => "Packet diagram",
        _ => return None,
    })
}

/// Summarises Mermaid `source`. Front matter and `%%` comments are skipped.
pub fn mermaid_summary(source: &str) -> MermaidSummary {
    let mut lines = source.lines().map(str::trim).filter(|l| !l.is_empty());
    let mut header = lines.next();
    if header == Some("---") {
        // YAML front matter: skip to the closing fence.
        header = lines
            .by_ref()
            .find(|l| *l == "---")
            .and_then(|_| lines.by_ref().find(|l| !l.starts_with("%%")));
    } else {
        while header.is_some_and(|l| l.starts_with("%%")) {
            header = lines.next();
        }
    }
    let Some(header) = header else {
        return MermaidSummary {
            diagram: "Unknown".to_string(),
            nodes: None,
            edges: None,
            statements: 0,
        };
    };
    let first = header.split_whitespace().next().unwrap_or("");
    let diagram = diagram_name(first);
    let body: Vec<&str> = lines.filter(|l| !l.starts_with("%%")).collect();
    let (nodes, edges) = match diagram {
        Some("Flowchart") => flow_stats(&body, false),
        Some("State diagram") => flow_stats(&body, true),
        Some("Sequence diagram") => sequence_stats(&body),
        _ => (None, None),
    };
    MermaidSummary {
        diagram: diagram.unwrap_or("Unknown").to_string(),
        nodes,
        edges,
        statements: body.len(),
    }
}

/// Counts distinct node ids and arrows in flowchart or state-diagram lines.
/// shortcut: shapes with unusual syntax (`A@{ shape: ... }`) and `--o`/`--x` heads
/// written without a space after the arrow may miscount; upgrade to a real parser.
fn flow_stats(body: &[&str], colon_label: bool) -> (Option<usize>, Option<usize>) {
    let mut ids = HashSet::new();
    let mut edges = 0;
    for line in body {
        let first = line.split_whitespace().next().unwrap_or("");
        if matches!(
            first,
            "subgraph"
                | "end"
                | "direction"
                | "classDef"
                | "class"
                | "style"
                | "linkStyle"
                | "click"
                | "title"
                | "accTitle"
                | "accDescr"
                | "note"
                | "state"
        ) {
            continue;
        }
        let line = if colon_label {
            line.split(':').next().unwrap_or("")
        } else {
            line
        };
        let flat = strip_labels(line);
        let chars: Vec<char> = flat.chars().collect();
        let mut text = String::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if "-=.~<>".contains(c) {
                let start = i;
                while i < chars.len() && "-=.~<>".contains(chars[i]) {
                    i += 1;
                }
                if i - start >= 2 {
                    edges += 1;
                    text.push(' ');
                    // Arrow heads `o` and `x` hug the arrow: `A --o B`.
                    if i < chars.len()
                        && matches!(chars[i], 'o' | 'x')
                        && chars.get(i + 1).is_none_or(|n| !n.is_alphanumeric())
                    {
                        i += 1;
                    }
                } else {
                    text.push(c);
                }
            } else {
                text.push(if c == '&' { ' ' } else { c });
                i += 1;
            }
        }
        for token in text.split_whitespace() {
            if token.chars().all(|c| c.is_alphanumeric() || c == '_') {
                ids.insert(token.to_string());
            }
        }
    }
    (Some(ids.len()), Some(edges))
}

/// Drops `[..]`, `(..)`, `{..}`, `"..."`, `|..|` label text and `:::class` shorthand.
fn strip_labels(line: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    let mut quoted = false;
    let mut piped = false;
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if quoted {
            quoted = c != '"';
        } else if c == '"' {
            quoted = true;
        } else if piped {
            piped = c != '|';
        } else if depth == 0 && c == '|' {
            piped = true;
        } else if "[({".contains(c) {
            depth += 1;
        } else if "])}".contains(c) {
            depth = depth.saturating_sub(1);
        } else if depth == 0 {
            if c == ':' && chars[i..].starts_with(&[':', ':', ':']) {
                i += 3;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                continue;
            }
            out.push(c);
        }
        i += 1;
    }
    out
}

/// Counts participants and messages in sequence-diagram lines.
fn sequence_stats(body: &[&str]) -> (Option<usize>, Option<usize>) {
    const ARROWS: [&str; 8] = ["-->>", "->>", "-->", "->", "--x", "-x", "--)", "-)"];
    let mut names = HashSet::new();
    let mut messages = 0;
    for line in body {
        let mut words = line.split_whitespace();
        match words.next() {
            Some("participant" | "actor") => {
                names.extend(words.next().map(str::to_string));
            }
            Some("Note" | "note") => {}
            _ => {
                let hit = ARROWS
                    .iter()
                    .filter_map(|arrow| line.find(arrow).map(|at| (at, arrow.len())))
                    .min_by_key(|(at, _)| *at);
                if let Some((at, len)) = hit {
                    messages += 1;
                    let left = &line[..at];
                    let right = line[at + len..].split(':').next().unwrap_or("");
                    for name in [left, right] {
                        let name = name.trim().trim_matches(['+', '-']).trim();
                        if !name.is_empty() {
                            names.insert(name.to_string());
                        }
                    }
                }
            }
        }
    }
    (Some(names.len()), Some(messages))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(name: &str) -> PreviewKind {
        detect_preview_kind(Path::new(name))
    }

    #[gpui_kit::test]
    fn a_link_in_a_file_does_not_start_what_it_names(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        cx.update(gpui_kit::init);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("notes.md");
        std::fs::write(
            &path,
            "[open the calculator now](file:///Applications/Calculator.app/)",
        )
        .unwrap();
        let (root, file) = (folder.path().to_path_buf(), path.clone());
        let window = cx.add_window(|window, cx| PreviewView::new(root, Some(file), window, cx));
        cx.run_until_parked();
        // The text is parsed after the frame that first draws it.
        for _ in 0..2 {
            cx.update_window(window.into(), |_, window, cx| window.render_frame(cx))
                .unwrap();
            cx.run_until_parked();
        }
        // Not through the view: the click itself updates it.
        cx.update_window(window.into(), |_, window, cx| {
            window.click_at(
                "preview-markdown-body",
                gpui_kit::point(gpui_kit::px(48.), gpui_kit::px(34.)),
                cx,
            );
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.opened_url(), None);
        window
            .update(cx, |view, _, _| {
                let status = view.status.clone().unwrap_or_default();
                assert!(
                    status.starts_with("Not opened"),
                    "the click lands: {status:?}"
                );
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn a_pictures_menu_has_t3_codes_rows(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("dot.png");
        // A 1x1 PNG.
        let png = [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 6, 0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 207,
            192, 240, 31, 0, 5, 0, 1, 255, 137, 153, 61, 29, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
            96, 130,
        ];
        std::fs::write(&path, png).unwrap();
        let (root, file) = (folder.path().to_path_buf(), path.clone());
        let window = cx.add_window(|window, cx| PreviewView::new(root, Some(file), window, cx));
        cx.run_until_parked();
        window
            .update(cx, |view, _, cx| {
                let rows = view.media_entries(&cx.weak_entity());
                assert_eq!(
                    crate::menus::outline(&rows),
                    [
                        "Copy full path",
                        "Copy relative path",
                        "Save image",
                        "Copy image",
                        "Copy file"
                    ]
                );
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn a_changed_file_is_read_again(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("notes.txt");
        std::fs::write(&path, "one").unwrap();
        let (root, file) = (folder.path().to_path_buf(), path.clone());
        let window = cx.add_window(|window, cx| PreviewView::new(root, Some(file), window, cx));
        cx.run_until_parked();
        std::fs::write(&path, "one two").unwrap();
        let later = SystemTime::now() + std::time::Duration::from_secs(5);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        window
            .update(cx, |view, _, cx| {
                assert_eq!(view.file_size, Some(3));
                view.reload_if_changed(cx);
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |view, _, cx| {
                assert_eq!(view.file_size, Some(7));
                let revision = view.revision;
                view.reload_if_changed(cx);
                assert_eq!(view.revision, revision);
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn files_open_html_as_an_inert_native_document(cx: &mut gpui_kit::TestAppContext) {
        use crate::workspace::Workspace;
        use gpui_kit::{base::Root, size, test::TestWindowExt as _};
        use perihelion_engine::{Engine, Isolation};

        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(
            folder.path().join("example.html"),
            r#"<h1>Offline fixture heading</h1>
            <p><a href="https://example.invalid/page">Read-only label</a></p>
            <img src="unused-picture.png"><script>Plain fixture text</script>"#,
        )
        .unwrap();
        std::fs::write(folder.path().join("example.md"), "# Normal Markdown").unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "HTML preview fixture", Isolation::ProjectRoot)
            .unwrap();
        let mut settings = engine.settings().unwrap();
        settings.default_provider_id = Some("perihelion-demo".into());
        engine.save_settings(&settings).unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    "{}",
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let checked = engine.clone();
        let frame = cx.open_window(size(px(1320.), px(900.)), |window, cx| {
            let workspace = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            Root::new(workspace, window, cx)
        });
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.click("toggle-right-panel", cx);
            window.render_frame(cx);
            window.click("surface-files", cx);
        })
        .unwrap();
        // The tree is listed off the UI thread.
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("file-row-example.html", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("preview-html-rendered").visible());
            assert_eq!(
                window
                    .find(gpui_kit::ElementId::NamedInteger(
                        "preview-html-block".into(),
                        0
                    ))
                    .label(),
                Some("Offline fixture heading"),
            );
            let label = window.find(gpui_kit::ElementId::NamedInteger(
                "preview-html-block".into(),
                1,
            ));
            assert_eq!(label.label(), Some("Read-only label"));
            assert_eq!(label.role(), Some(gpui_kit::Role::Label));
            assert!(
                window
                    .try_find(gpui_kit::ElementId::NamedInteger(
                        "preview-html-block".into(),
                        2
                    ))
                    .is_none()
            );
            for action in [
                "preview-html-browser",
                "preview-external",
                "preview-mention",
            ] {
                assert!(window.try_find(action).is_none(), "{action}");
            }
            assert!(checked.store().list_runs(&thread.id).unwrap().is_empty());
        })
        .unwrap();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("file-row-example.md", cx);
            window.render_frame(cx);
            window.click("file-rendered", cx);
        })
        .unwrap();
        cx.run_until_parked();
        // The frame that creates the drawn view; its file is read after it.
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("preview-markdown-body").visible());
            assert!(window.find("file-open-in").visible());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn files_open_both_data_formats_in_the_native_rich_preview(cx: &mut gpui_kit::TestAppContext) {
        use crate::workspace::Workspace;
        use gpui_kit::{base::Root, size, test::TestWindowExt as _};
        use perihelion_engine::{Engine, Isolation};

        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let csv = "name,expression\nAlice,=1+1\n";
        let notebook = r#"{"nbformat":4,"cells":[{"cell_type":"code","source":"<script>literal</script>","outputs":[{"output_type":"stream","text":"saved text"},{"output_type":"display_data","data":{"text/html":"<img src='https://example.invalid/private'>"}}]}]}"#;
        std::fs::write(folder.path().join("example.csv"), csv).unwrap();
        std::fs::write(folder.path().join("example.ipynb"), notebook).unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Data preview fixture", Isolation::ProjectRoot)
            .unwrap();
        let mut settings = engine.settings().unwrap();
        settings.default_provider_id = Some("perihelion-demo".into());
        engine.save_settings(&settings).unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    "{}",
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let checked = engine.clone();
        let frame = cx.open_window(size(px(1320.), px(900.)), |window, cx| {
            let workspace = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            Root::new(workspace, window, cx)
        });
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.click("toggle-right-panel", cx);
            window.render_frame(cx);
            window.click("surface-files", cx);
        })
        .unwrap();
        // The tree is listed off the UI thread.
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("file-row-example.csv", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("preview-data-table").visible());
            assert!(window.try_find("preview-external").is_none());
        })
        .unwrap();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("file-row-example.ipynb", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("preview-data-notebook").visible());
            assert!(window.try_find("preview-external").is_none());
            assert!(window.try_find("preview-html-browser").is_none());
        })
        .unwrap();
        assert!(checked.store().list_runs(&thread.id).unwrap().is_empty());
        assert_eq!(
            std::fs::read_to_string(folder.path().join("example.csv")).unwrap(),
            csv
        );
        assert_eq!(
            std::fs::read_to_string(folder.path().join("example.ipynb")).unwrap(),
            notebook
        );
    }

    #[gpui_kit::test]
    fn files_render_static_svg_and_list_zip_without_a_chat_or_file_write(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::workspace::Workspace;
        use gpui_kit::{base::Root, size, test::TestWindowExt as _};
        use perihelion_engine::{Engine, Isolation};

        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><rect fill="red" width="80" height="40"/></svg>"#;
        let mut zip = [0u8; 22];
        zip[..4].copy_from_slice(b"PK\x05\x06"); // Valid empty ZIP directory.
        let svg_path = folder.path().join("example.svg");
        let zip_path = folder.path().join("example.zip");
        std::fs::write(&svg_path, svg).unwrap();
        std::fs::write(&zip_path, zip).unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(
                &project.id,
                "Static preview fixture",
                Isolation::ProjectRoot,
            )
            .unwrap();
        let mut settings = engine.settings().unwrap();
        settings.default_provider_id = Some("perihelion-demo".into());
        engine.save_settings(&settings).unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    "{}",
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let checked = engine.clone();
        let frame = cx.open_window(size(px(1320.), px(900.)), |window, cx| {
            let workspace = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            Root::new(workspace, window, cx)
        });
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.click("toggle-right-panel", cx);
            window.render_frame(cx);
            window.click("surface-files", cx);
        })
        .unwrap();
        // The tree is listed off the UI thread.
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("file-row-example.svg", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("preview-zoom-fit").visible());
            assert!(window.try_find("preview-external").is_none());
        })
        .unwrap();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("file-row-example.zip", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("preview-archive-list").visible());
            assert!(window.try_find("preview-external").is_none());
        })
        .unwrap();
        assert!(checked.store().list_runs(&thread.id).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&svg_path).unwrap(), svg);
        assert_eq!(std::fs::read(&zip_path).unwrap(), zip);
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 2);
    }

    #[gpui_kit::test]
    fn files_render_mermaid_shapes_and_offer_inert_source_fallback(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::workspace::Workspace;
        use gpui_kit::{base::Root, size, test::TestWindowExt as _};
        use perihelion_engine::{Engine, Isolation};

        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let flow = "flowchart TD\nA([Start]) --> B{Ready?}\nB -->|Yes| C[Done]\n";
        let unsupported = "sequenceDiagram\nalt unsupported\nAlice->>Bob: Only source\nend\n";
        let sequence = "sequenceDiagram\nactor A as Customer\nparticipant B as App\nA->>B: Request\nNote over A,B: Pending\nB-->>A: Ready\n";
        let sequence_path = folder.path().join("sequence.mmd");
        std::fs::write(&sequence_path, sequence).unwrap();
        let flow_path = folder.path().join("flow.mmd");
        let source_path = folder.path().join("messages.mermaid");
        std::fs::write(&flow_path, flow).unwrap();
        std::fs::write(&source_path, unsupported).unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Diagram fixture", Isolation::ProjectRoot)
            .unwrap();
        let mut settings = engine.settings().unwrap();
        settings.default_provider_id = Some("perihelion-demo".into());
        engine.save_settings(&settings).unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    "{}",
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let checked = engine.clone();
        let frame = cx.open_window(size(px(1320.), px(900.)), |window, cx| {
            let workspace = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            Root::new(workspace, window, cx)
        });
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.click("toggle-right-panel", cx);
            window.render_frame(cx);
            window.click("surface-files", cx);
        })
        .unwrap();
        // The tree is listed off the UI thread.
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("file-row-flow.mmd", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("preview-mermaid-diagram").visible());
            let start = window.find("preview-mermaid-node-0");
            let finish = window.find("preview-mermaid-node-2");
            assert!(start.visible());
            assert!(finish.visible());
            assert!(start.bounds().size.width > px(60.));
            assert!(start.bounds().origin.y < finish.bounds().origin.y);
            assert!(window.find("preview-mermaid-edge-1").visible());
            assert!(window.try_find("preview-mermaid-browser").is_none());
            assert!(window.try_find("preview-external").is_none());
            // The file surface's toggle shows the source in the editor, and back.
            window.click("file-rendered", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("file-edit-save").visible());
            assert!(window.try_find("preview-mermaid-diagram").is_none());
            window.click("file-rendered", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("preview-mermaid-diagram").visible());
        })
        .unwrap();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("file-row-sequence.mmd", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("preview-mermaid-diagram").visible());
            let actor = window.find("preview-mermaid-node-0");
            let app = window.find("preview-mermaid-node-1");
            assert!(actor.visible() && app.visible());
            assert!(actor.bounds().origin.x < app.bounds().origin.x);
            assert_eq!(actor.bounds().origin.y, app.bounds().origin.y);
            let request = window.find("preview-mermaid-edge-0");
            let note = window.find("preview-mermaid-note-0");
            let reply = window.find("preview-mermaid-edge-1");
            assert!(request.visible() && note.visible() && reply.visible());
            assert!(request.bounds().origin.y < note.bounds().origin.y);
            assert!(note.bounds().origin.y < reply.bounds().origin.y);
        })
        .unwrap();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("file-row-messages.mermaid", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("preview-mermaid-unsupported").visible());
            assert!(window.try_find("preview-mermaid-diagram").is_none());
            assert!(window.try_find("preview-mermaid-browser").is_none());
            assert!(window.try_find("preview-external").is_none());
        })
        .unwrap();
        assert!(checked.store().list_runs(&thread.id).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&flow_path).unwrap(), flow);
        assert_eq!(std::fs::read_to_string(&source_path).unwrap(), unsupported);
        assert_eq!(std::fs::read_to_string(&sequence_path).unwrap(), sequence);
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 3);
    }

    #[test]
    fn detects_kinds_by_extension() {
        for name in ["a.png", "a.jpg", "a.JPEG", "dir/a.gif", "a.webp", "a.BMP"] {
            assert_eq!(kind(name), PreviewKind::Image, "{name}");
        }
        for name in ["README.md", "a.markdown", "a.mdx"] {
            assert_eq!(kind(name), PreviewKind::Markdown, "{name}");
        }
        assert_eq!(kind("index.html"), PreviewKind::Html);
        assert_eq!(kind("a.HTM"), PreviewKind::Html);
        assert_eq!(kind("a.mmd"), PreviewKind::Mermaid);
        assert_eq!(kind("a.mermaid"), PreviewKind::Mermaid);
        assert_eq!(kind("p.PDF"), PreviewKind::Pdf);
        assert_eq!(kind("tone.WAV"), PreviewKind::Audio);
        assert_eq!(kind("clip.MP4"), PreviewKind::Video);
        for name in ["a.docx", "a.rtf", "a.odt", "a.epub"] {
            assert_eq!(kind(name), PreviewKind::Document, "{name}");
        }
        assert_eq!(kind("a.CSV"), PreviewKind::Table);
        assert_eq!(kind("a.tsv"), PreviewKind::Table);
        assert_eq!(kind("lab.ipynb"), PreviewKind::Notebook);
        assert_eq!(kind("image.SVG"), PreviewKind::Svg);
        assert_eq!(kind("a.zip"), PreviewKind::Archive);
        for name in ["main.rs", "Makefile", ".gitignore", "a.tar.gz"] {
            assert_eq!(kind(name), PreviewKind::Code, "{name}");
        }
    }

    #[test]
    fn summarises_flowcharts() {
        let summary = mermaid_summary(
            "flowchart TD\n  A[Start] --> B{Ok?}\n  B -->|yes| C[Done]\n  B -.->|no| A\n",
        );
        assert_eq!(summary.diagram, "Flowchart");
        assert_eq!(summary.nodes, Some(3));
        assert_eq!(summary.edges, Some(3));
        assert_eq!(summary.statements, 3);
        assert_eq!(
            summary.describe(),
            "Flowchart \u{b7} 3 nodes \u{b7} 3 edges \u{b7} 3 statements"
        );
    }

    #[test]
    fn summarises_sequence_diagrams() {
        let summary = mermaid_summary(
            "sequenceDiagram\n  participant A as Alice\n  A->>B: hi\n  B-->>A: yo\n  Note over A,B: a->b\n",
        );
        assert_eq!(summary.diagram, "Sequence diagram");
        assert_eq!(summary.nodes, Some(2));
        assert_eq!(summary.edges, Some(2));
    }

    #[test]
    fn skips_front_matter_and_comments() {
        let summary = mermaid_summary("---\ntitle: x\n---\n%% note\ngraph LR\nA-->B\nB-->C\n");
        assert_eq!(summary.diagram, "Flowchart");
        assert_eq!(summary.nodes, Some(3));
        assert_eq!(summary.edges, Some(2));
        let summary = mermaid_summary("%% only\n%% comments\n");
        assert_eq!(summary.diagram, "Unknown");
        assert_eq!(summary.statements, 0);
    }

    #[test]
    fn summarises_state_and_other_diagrams() {
        let state = mermaid_summary("stateDiagram-v2\n  [*] --> Idle\n  Idle --> Busy : start\n");
        assert_eq!(state.diagram, "State diagram");
        assert_eq!(state.nodes, Some(2));
        assert_eq!(state.edges, Some(2));
        let pie = mermaid_summary("pie title Pets\n  \"Dogs\" : 3\n");
        assert_eq!(pie.diagram, "Pie chart");
        assert_eq!((pie.nodes, pie.edges, pie.statements), (None, None, 1));
        assert_eq!(mermaid_summary("hello\nworld").diagram, "Unknown");
    }

    #[test]
    fn steps_zoom_within_bounds() {
        assert_eq!(step_zoom(None, true), 1.5);
        assert_eq!(step_zoom(None, false), 0.75);
        assert_eq!(step_zoom(Some(4.0), true), 4.0);
        assert_eq!(step_zoom(Some(0.1), false), 0.1);
        assert_eq!(step_zoom(Some(0.5), true), 0.75);
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(human_size(12), "12 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn reads_image_dimensions() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(image_dimensions(&png), Some((640, 480)));

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&[0x20, 0x01, 0x10, 0x00]);
        assert_eq!(image_dimensions(&gif), Some((288, 16)));

        // SOI, an APP0 segment to skip, then SOF0 with height 300 and width 500.
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00];
        jpeg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08, 0x01, 0x2C, 0x01, 0xF4, 0x03]);
        assert_eq!(image_dimensions(&jpeg), Some((500, 300)));

        let mut webp = b"RIFF\0\0\0\0WEBPVP8X\n\0\0\0\0\0\0\0".to_vec();
        webp.extend_from_slice(&[99, 0, 0, 49, 0, 0]);
        assert_eq!(image_dimensions(&webp), Some((100, 50)));

        assert_eq!(image_dimensions(b"not an image at all, really not"), None);
        assert_eq!(image_dimensions(b""), None);
    }

    #[test]
    fn parses_mdls_output() {
        let rows = parse_mdls(
            "kMDItemAuthors = (\n    \"Ada\",\n    \"Grace\"\n)\n\
             kMDItemKind = \"PDF document\"\nkMDItemTitle = (null)\n\
             kMDItemNumberOfPages = 12\n",
        );
        assert_eq!(
            rows,
            vec![
                ("Authors".to_string(), "Ada, Grace".to_string()),
                ("Kind".to_string(), "PDF document".to_string()),
                ("Pages".to_string(), "12".to_string()),
            ]
        );
    }

    fn fixture(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("perihelion-preview-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loads_text_with_caps_and_refuses_binary() {
        let dir = fixture("load");
        std::fs::write(dir.join("long.rs"), "x\n".repeat(TEXT_LINES + 5)).unwrap();
        let (size, content) = load(&dir.join("long.rs"), PreviewKind::Code);
        assert_eq!(size, 2 * (TEXT_LINES as u64 + 5));
        match content {
            Content::Code(body) => {
                assert_eq!(body.lines.len(), TEXT_LINES);
                assert!(body.truncated);
            }
            other => panic!("unexpected {other:?}"),
        }

        std::fs::write(dir.join("small.md"), "# Hi\n").unwrap();
        match load(&dir.join("small.md"), PreviewKind::Markdown).1 {
            Content::Markdown { source, body } => {
                assert_eq!(source.as_ref(), "# Hi\n");
                assert!(!body.truncated);
            }
            other => panic!("unexpected {other:?}"),
        }

        std::fs::write(dir.join("bin.rs"), b"a\0b").unwrap();
        assert!(matches!(
            load(&dir.join("bin.rs"), PreviewKind::Code).1,
            Content::Failed(_)
        ));
        assert!(matches!(
            load(&dir.join("missing.rs"), PreviewKind::Code).1,
            Content::Failed(_)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn loads_image_and_mermaid() {
        let dir = fixture("image");
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&2u32.to_be_bytes());
        png.extend_from_slice(&3u32.to_be_bytes());
        std::fs::write(dir.join("a.png"), &png).unwrap();
        match load(&dir.join("a.png"), PreviewKind::Image).1 {
            Content::Image { format, dims, .. } => {
                assert_eq!(format, "PNG");
                assert_eq!(dims, Some((2, 3)));
            }
            other => panic!("unexpected {other:?}"),
        }

        std::fs::write(dir.join("d.mmd"), "graph TD\nA-->B\n").unwrap();
        match load(&dir.join("d.mmd"), PreviewKind::Mermaid).1 {
            Content::Mermaid {
                summary,
                body,
                diagram,
            } => {
                assert_eq!(summary.diagram, "Flowchart");
                assert_eq!(body.lines, ["graph TD", "A-->B"]);
                assert!(diagram.is_ok());
            }
            other => panic!("unexpected {other:?}"),
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
