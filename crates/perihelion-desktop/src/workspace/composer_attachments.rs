//! One local viewer for composer chips and explicitly selected sent files.
//! Opening a preview never changes a message, sends a turn or uploads data.
use super::media_viewer::MediaViewer;
use super::snapshot_card::{
    Copied, PictureAt, card_picture, clean, sent_source, sent_thumbnail, snapshot_card,
};
use super::*;
use crate::attachment_preview::{
    CARD_EDGE, PickedAttachment, Picture, PreviewResult, SentPreview, THUMB_EDGE, VIEW_EDGE,
    file_size, image_format, read_picture, read_sent_preview, record_attachment,
};
use crate::preview_view::PreviewView;
use gpui_kit::{
    ObjectFit, StyledImage as _, Task,
    base::TestSupportExt as _,
    component::{WindowExt as _, dialog::DialogId},
};
use perihelion_core::{
    CapturedFrom, SENT_ATTACHMENTS_LIMIT, SentAttachment, SentAttachmentLocator, SentAttachments,
};
use perihelion_engine::snapshots::SnapShotSource;
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::Arc;

pub(super) type AttachmentOrigins = HashMap<String, PickedAttachment>;

pub(super) fn add_attachment(
    files: &mut Vec<String>,
    origins: &mut AttachmentOrigins,
    path: &Path,
    workdir: &Path,
    pasted: bool,
) {
    let shown = attachment_label(path, workdir);
    if !files.contains(&shown) {
        let origin = if pasted {
            PickedAttachment::pasted(path, workdir)
        } else {
            PickedAttachment::local(path, workdir)
        };
        if let Some(source) = origin {
            origins.insert(shown.clone(), source);
        }
        files.push(shown);
    }
}

/// Puts back the source a saved captured picture had.
pub(super) fn set_source(
    origins: &mut AttachmentOrigins,
    path: &Path,
    workdir: &Path,
    saved: Option<&str>,
) {
    let source = saved.and_then(|json| serde_json::from_str(json).ok());
    if let (Some(source), Some(origin)) =
        (source, origins.get_mut(&attachment_label(path, workdir)))
    {
        origin.snap = Some(std::sync::Arc::new(source));
    }
}

/// Copy just the bounded chip selection for background validation; never
/// tokenize the provider prompt or clone the whole composer draft.
pub(super) struct AttachmentSelection {
    entries: Vec<(String, Option<PickedAttachment>)>,
    more: usize,
    /// Of every captured picture, listed or not.
    pub(super) captures: Vec<perihelion_engine::snapshots::SnapShotSource>,
}

impl AttachmentSelection {
    pub(super) fn from_draft(draft: &ComposerDraft) -> Self {
        Self {
            entries: draft
                .files
                .iter()
                .take(SENT_ATTACHMENTS_LIMIT)
                .map(|file| {
                    (
                        safe_label(&file_name(file)),
                        draft.attachment_origins.get(file).cloned(),
                    )
                })
                .collect(),
            more: draft.files.len().saturating_sub(SENT_ATTACHMENTS_LIMIT),
            captures: (draft.files.iter())
                .filter_map(|file| draft.attachment_origins.get(file)?.snap.as_deref())
                .cloned()
                .collect(),
        }
    }

    pub(super) fn record(self, checkout: &Path) -> (Vec<SentAttachment>, usize) {
        let entries = self
            .entries
            .into_iter()
            .map(|(name, origin)| SentAttachment {
                name,
                captured: origin.as_ref().and_then(|input| {
                    let source = input.snap.as_deref()?;
                    Some(perihelion_core::CapturedFrom {
                        app_name: safe_label(&source.app_name),
                        window_title: clean(&source.window_title),
                        source: serde_json::to_string(source).ok(),
                    })
                }),
                locator: origin
                    .as_ref()
                    .and_then(|input| record_attachment(input, checkout)),
            })
            .collect();
        (entries, self.more)
    }
}

pub(super) fn safe_label(name: &str) -> String {
    let name = clean(name);
    if name.trim().is_empty() {
        "Attachment".to_owned()
    } else {
        name
    }
}

/// The app and its window's title, on a captured picture.
fn captured_label(app: &str, title: &str) -> String {
    let (app, title) = (safe_label(app), safe_label(title));
    if title == app || title == "Attachment" {
        app
    } else {
        format!("{app} · {title}")
    }
}

const THUMB_LIMIT: usize = 12;

/// A capture, and its app's icon when it has one.
type CardIcon = (Arc<SnapShotSource>, Option<Arc<gpui_kit::Image>>);

#[derive(Default)]
pub(super) struct DraftAttachmentPreviews {
    scope: Option<(ThreadId, Vec<String>)>,
    thumbnails: HashMap<String, PreviewResult<Picture>>,
    thumbnail_load: Option<Task<()>>,
    viewer: Option<ActiveViewer>,
    /// The picture viewer on screen.
    media: Option<(DialogId, Entity<MediaViewer>)>,
    /// The sources of the chat's sent captures, each read once: a card is drawn
    /// in every frame.
    sent: RefCell<HashMap<(ItemId, usize), Arc<SnapShotSource>>>,
    /// The icons of the captures on screen.
    pub(super) icons: RefCell<Vec<CardIcon>>,
    pub(super) copied: Option<Copied>,
    pub(super) copied_mark: Rc<RefCell<Option<SharedString>>>,
}

struct ViewerState {
    closed: Cell<bool>,
    content: RefCell<Option<PreviewResult<SentPreview>>>,
    rich: RefCell<Option<Entity<PreviewView>>>,
}

enum ViewerSource {
    Draft { file: String },
    Sent { item: ItemId, created_at: i64 },
}

struct ViewerScope {
    thread: ThreadId,
    workdir: PathBuf,
    source: ViewerSource,
}

impl ViewerScope {
    fn is_current(&self, workspace: &Workspace) -> bool {
        let Some(open) = workspace.open.as_ref().filter(|open| {
            workspace.panel == Panel::Chat
                && open.thread.id == self.thread
                && open.workdir == self.workdir
        }) else {
            return false;
        };
        match &self.source {
            ViewerSource::Draft { file } => workspace.attached_files.contains(file),
            ViewerSource::Sent { item, created_at } => {
                find_sent_item(open, item, *created_at).is_some()
            }
        }
    }
}

pub(super) fn find_sent_item<'a>(
    open: &'a OpenThread,
    item: &ItemId,
    created_at: i64,
) -> Option<&'a Item> {
    let first = open
        .items
        .partition_point(|row| row.created_at < created_at);
    open.items[first..]
        .iter()
        .take_while(|row| row.created_at == created_at)
        .find(|row| &row.id == item)
}

enum ViewerLoad {
    Draft(PathBuf, Option<PickedAttachment>, PathBuf),
    Sent(SentAttachmentLocator, PathBuf),
    /// A file the app kept itself, in a folder of its own.
    Kept(PathBuf),
}

impl ViewerLoad {
    fn read(self) -> PreviewResult<SentPreview> {
        match self {
            Self::Draft(path, _, _) if image_format(&path).is_some() => {
                read_picture(&path, VIEW_EDGE).map(SentPreview::Picture)
            }
            Self::Draft(path, origin, workdir) => {
                // Only a picker/drop/paste recorded inside this checkout grants
                // rich preview. A display path or typed @mention grants nothing.
                if let Some(locator) = origin.and_then(|input| record_attachment(&input, &workdir))
                {
                    return read_sent_preview(&locator, &workdir);
                }
                file_size(&path).map(|bytes| SentPreview::File { bytes })
            }
            Self::Sent(locator, workdir) => read_sent_preview(&locator, &workdir),
            Self::Kept(path) => {
                let (locator, folder) = kept_file(&path).ok_or(KEPT_GONE)?;
                read_sent_preview(&locator, &folder)
            }
        }
    }
}

/// How a file the app kept itself is read: as a sent one in the folder it lies in.
pub(super) fn kept_file(path: &Path) -> Option<(SentAttachmentLocator, PathBuf)> {
    let folder = path.parent()?;
    let file = PickedAttachment::local(path, folder)?;
    Some((record_attachment(&file, folder)?, folder.to_owned()))
}

/// The words of a sent attachment that is gone.
pub(super) const KEPT_GONE: &str = "The original attachment is no longer available in this chat.";

struct ActiveViewer {
    scope: ViewerScope,
    id: DialogId,
    state: Rc<ViewerState>,
    _load: Task<()>,
}

/// Whether `path` is a video the viewer can hand to the player.
fn plays(path: &Path) -> bool {
    cfg!(target_os = "macos")
        && crate::preview_view::detect_preview_kind(path) == crate::preview_view::PreviewKind::Video
}

pub(super) fn file_name(file: &str) -> String {
    Path::new(file)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(file)
        .to_owned()
}

fn size_label(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

impl DraftAttachmentPreviews {
    /// Asks about a drawing that is not saved, if there is one.
    pub(super) fn ask_about_drawing(&self, cx: &mut App) -> bool {
        let Some((_, viewer)) = &self.media else {
            return false;
        };
        viewer.update(cx, |viewer, cx| {
            let ask = !viewer.closed && viewer.unsaved(cx);
            if ask {
                viewer.ask_to_discard(cx);
            }
            ask
        })
    }

    pub(super) fn has_viewer(&self) -> bool {
        self.viewer.is_some() || self.media.is_some()
    }

    #[cfg(test)]
    pub(super) fn media_viewer(&self) -> Option<Entity<MediaViewer>> {
        self.media.as_ref().map(|(_, viewer)| viewer.clone())
    }

    pub(super) fn set_media(&mut self, media: (DialogId, Entity<MediaViewer>)) {
        self.media = Some(media);
    }
}

impl Workspace {
    /// Closes the picture viewer once it is shut or its pictures are gone.
    fn sync_media_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, viewer)) = &self.attachment_previews.media else {
            return;
        };
        let shown = viewer.read(cx);
        // A drawing is never taken away by what happens behind it.
        if !shown.closed && (shown.unsaved(cx) || self.media_is_current(shown)) {
            return;
        }
        let (id, was_open) = (*id, !shown.closed);
        self.attachment_previews.media = None;
        if was_open {
            window.defer(cx, move |window, cx| window.close_dialog_by_id(id, cx));
        }
    }

    pub(super) fn sync_attachment_previews(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_media_viewer(window, cx);
        let chat = self.open.as_ref().filter(|_| self.page() == Panel::Chat);
        let close_viewer = self
            .attachment_previews
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.state.closed.get() || !viewer.scope.is_current(self));
        let previews = &mut self.attachment_previews;
        if close_viewer && let Some(viewer) = previews.viewer.take() {
            let was_open = !viewer.state.closed.replace(true);
            #[cfg(target_os = "macos")]
            if let Some(view) = viewer.state.rich.borrow().as_ref() {
                view.update(cx, PreviewView::stop_attachment_audio);
            }
            viewer.state.rich.borrow_mut().take();
            if let Some(Ok(SentPreview::Picture(picture))) =
                viewer.state.content.borrow_mut().take()
            {
                let _ = window.drop_image(picture.frame);
            }
            if was_open {
                let id = viewer.id;
                window.defer(cx, move |window, cx| window.close_dialog_by_id(id, cx));
            }
        }

        let scope = chat.map(|open| {
            (
                open.thread.id.clone(),
                self.attached_files
                    .iter()
                    .filter(|file| image_format(Path::new(file)).is_some())
                    .take(THUMB_LIMIT)
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        });
        if previews.scope == scope {
            return;
        }
        let same_thread = previews
            .scope
            .as_ref()
            .zip(scope.as_ref())
            .is_some_and(|(old, new)| old.0 == new.0);
        if !same_thread {
            previews.sent.borrow_mut().clear();
            previews.icons.borrow_mut().clear();
        }
        previews.thumbnail_load = None;
        previews.thumbnails.retain(|file, result| {
            let keep = same_thread
                && scope
                    .as_ref()
                    .is_some_and(|(_, files)| files.contains(file));
            if !keep && let Ok(picture) = result {
                let _ = window.drop_image(picture.frame.clone());
            }
            keep
        });
        previews.scope = scope.clone();
        let (Some(open), Some(scope)) = (chat, scope) else {
            return;
        };
        let workdir = open.workdir.clone();
        let missing: Vec<_> = scope
            .1
            .iter()
            .filter(|file| !previews.thumbnails.contains_key(*file))
            .map(|file| {
                let captured =
                    (self.attachment_origins.get(file)).is_some_and(|origin| origin.snap.is_some());
                let edge = if captured { CARD_EDGE } else { THUMB_EDGE };
                (file.clone(), edge)
            })
            .collect();
        if missing.is_empty() {
            return;
        }
        previews.thumbnail_load = Some(cx.spawn(async move |this, cx| {
            for (file, edge) in missing {
                let path = workdir.join(&file);
                let result = cx
                    .background_spawn(async move { read_picture(&path, edge) })
                    .await;
                let applied = this.update(cx, |this, cx| {
                    let previews = &mut this.attachment_previews;
                    if previews.scope.as_ref() != Some(&scope) {
                        return false;
                    }
                    previews.thumbnails.insert(file, result);
                    cx.notify();
                    true
                });
                if !applied.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    pub(super) fn render_pending_attachments(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.attached_files.is_empty() {
            return None;
        }
        let palette = theme::palette(cx);
        Some(
            h_flex()
                .id("pending-attachments")
                .max_h(px(156.))
                .overflow_y_scroll()
                .flex_wrap()
                .gap_2()
                .children(self.attached_files.iter().enumerate().map(|(ix, file)| {
                    let snap =
                        (self.attachment_origins.get(file)).and_then(|origin| origin.snap.clone());
                    let name = snap.as_deref().map_or_else(
                        || file_name(file),
                        |s| captured_label(&s.app_name, &s.window_title),
                    );
                    let path = file.clone();
                    let to_remove = file.clone();
                    let thumb = self.attachment_previews.thumbnails.get(file);
                    let mut preview =
                        Button::new(SharedString::from(format!("preview-attachment-{ix}")))
                            .ghost()
                            .small()
                            .min_w_0()
                            .max_w(px(164.))
                            .accessibility_label(format!("Preview {name}"))
                            .tooltip(match thumb {
                                Some(Err(message)) => format!("{name}: {message}"),
                                _ => format!("Preview {name}"),
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_attachment_preview(&path, window, cx)
                            }));
                    let remove = Button::new(SharedString::from(format!("detach-{ix}")))
                        .xsmall()
                        .icon(IconName::X)
                        .accessibility_label(format!("Remove {name}"))
                        .tooltip(format!("Remove {name}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.attached_files.retain(|file| file != &to_remove);
                            this.attachment_origins.remove(&to_remove);
                            if let Some(open) = &this.open {
                                let removed = std::slice::from_ref(&to_remove);
                                this.drop_recordings(&open.thread.id, removed);
                            }
                            this.schedule_composer_draft_save(cx);
                            cx.notify();
                        }));
                    if let Some(source) = snap {
                        let picture = preview.p_0().max_w_full().w_full().h_full().when_some(
                            thumb.and_then(|thumb| thumb.as_ref().ok()),
                            |button, picture| button.child(card_picture(picture.frame.clone())),
                        );
                        let at = (self.open.as_ref())
                            .map(|open| PictureAt::Draft(open.workdir.join(file)));
                        let shown = self.snapshot_shown(source, at, cx);
                        return snapshot_card(
                            &format!("draft-{ix}"),
                            picture.into_any_element(),
                            &shown,
                            cx,
                        )
                        .child(div().absolute().top_1().right_1().child(remove))
                        .into_any_element();
                    }
                    if let Some(Ok(picture)) = thumb {
                        preview = preview.h(px(62.)).px_1().child(
                            img(picture.frame.clone())
                                .w(px(56.))
                                .h(px(50.))
                                .rounded(cx.theme().radius)
                                .object_fit(ObjectFit::Contain),
                        );
                    } else {
                        preview = preview.icon(if image_format(Path::new(file)).is_some() {
                            IconName::Image
                        } else {
                            IconName::FileText
                        });
                    }
                    preview =
                        preview.child(div().min_w_0().truncate().text_xs().child(name.clone()));
                    h_flex()
                        .min_w_0()
                        .gap_0p5()
                        .pr_0p5()
                        .rounded(cx.theme().radius)
                        .bg(palette.inset)
                        .child(preview)
                        .child(remove.ghost())
                        .into_any_element()
                }))
                .into_any_element(),
        )
    }

    pub(super) fn render_sent_attachments(
        &self,
        item: &Item,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let row = h_flex().mt_1().gap_1().flex_wrap();
        let Some(saved) = SentAttachments::from_item(item, &open.thread.id) else {
            // Old rows contain only a display/prompt string, never sufficient
            // to authorize opening a file. Ordinary @mentions stay plain.
            let raw = item.text.strip_prefix(PLAN_PREFIX).unwrap_or(&item.text);
            if !raw.starts_with('@') {
                return None;
            }
            let bounded = raw.get(..raw.floor_char_boundary(raw.len().min(4096)))?;
            let (first, _) = bounded.split_once("\n\n")?;
            let looks_like_files = first.contains(['.', '/', '"']) && only_mentions(first);
            return looks_like_files.then(|| {
                row.child(
                    div()
                        .id(SharedString::from(format!(
                            "sent-attachments-legacy-{}",
                            item.id
                        )))
                        .test_support()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Original attachment preview unavailable"),
                )
                .into_any_element()
            });
        };
        let row = row.children(saved.entries.into_iter().enumerate().map(|(ix, entry)| {
            let name = safe_label(&entry.name);
            let name = entry.captured.as_ref().map_or(name, |from| {
                captured_label(&from.app_name, &from.window_title)
            });
            let tag = SharedString::from(format!("sent-attachment-{}-{ix}", item.id));
            if let Some(from) = &entry.captured {
                let source = self.sent_capture(&item.id, ix, from);
                let key = format!("{}-{ix}", item.id);
                let picture = match &entry.locator {
                    Some(locator) => {
                        let item_id = item.id.clone();
                        let thread = open.thread.id.clone();
                        let created_at = item.created_at;
                        Button::new(tag)
                            .ghost()
                            .p_0()
                            .size_full()
                            .accessibility_label(format!("Preview sent attachment {name}"))
                            .tooltip(format!("Preview {name} from this message"))
                            .child(card_picture(sent_thumbnail(locator, &open.workdir)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_sent_attachment(
                                    &thread, &item_id, created_at, ix, window, cx,
                                );
                            }))
                            .into_any_element()
                    }
                    None => div()
                        .id(tag)
                        .test_support()
                        .p_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Preview unavailable")
                        .into_any_element(),
                };
                let at = (entry.locator.clone())
                    .map(|locator| PictureAt::Sent(locator, open.workdir.clone()));
                let shown = self.snapshot_shown(source, at, cx);
                return snapshot_card(&key, picture, &shown, cx).into_any_element();
            }
            let Some(locator) = entry.locator else {
                return div()
                    .id(tag)
                    .test_support()
                    .rounded(cx.theme().radius)
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{name} · Preview unavailable"))
                    .into_any_element();
            };
            let icon = if image_format(Path::new(&locator.relative_path)).is_some() {
                IconName::Image
            } else {
                IconName::FileText
            };
            let item_id = item.id.clone();
            let thread = open.thread.id.clone();
            let created_at = item.created_at;
            Button::new(tag)
                .ghost()
                .small()
                .icon(icon)
                .max_w(px(260.))
                .min_w_0()
                .accessibility_label(format!("Preview sent attachment {name}"))
                .tooltip(format!("Preview {name} from this message"))
                .child(div().min_w_0().truncate().text_xs().child(name))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_sent_attachment(&thread, &item_id, created_at, ix, window, cx);
                }))
                .into_any_element()
        }));
        Some(
            row.when(saved.more > 0, |row| {
                row.child(
                    div()
                        .px_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{} more · Preview unavailable", saved.more)),
                )
            })
            .into_any_element(),
        )
    }

    fn open_attachment_preview(&mut self, file: &str, window: &mut Window, cx: &mut Context<Self>) {
        if image_format(Path::new(file)).is_some() {
            return self.open_draft_pictures(file, window, cx);
        }
        let Some(open) = &self.open else { return };
        // As for a sent one, only a file picked, dropped or pasted here is read.
        if plays(Path::new(file))
            && let Some(origin) = self.attachment_origins.get(file)
            && let Some(locator) = record_attachment(origin, &open.workdir)
        {
            let (workdir, draft) = (open.workdir.clone(), Some(file.to_owned()));
            return self.open_video(file_name(file), locator, workdir, None, draft, window, cx);
        }
        let scope = ViewerScope {
            thread: open.thread.id.clone(),
            workdir: open.workdir.clone(),
            source: ViewerSource::Draft {
                file: file.to_owned(),
            },
        };
        let load = ViewerLoad::Draft(
            open.workdir.join(file),
            self.attachment_origins.get(file).cloned(),
            open.workdir.clone(),
        );
        self.show_attachment_viewer(scope, file_name(file), load, window, cx);
    }

    /// The source of capture `ix` in the sent message `item`, read once.
    pub(super) fn sent_capture(
        &self,
        item: &ItemId,
        ix: usize,
        from: &CapturedFrom,
    ) -> Arc<SnapShotSource> {
        (self.attachment_previews.sent.borrow_mut())
            .entry((item.clone(), ix))
            .or_insert_with(|| Arc::new(sent_source(from)))
            .clone()
    }

    fn open_sent_attachment(
        &mut self,
        thread: &ThreadId,
        item: &ItemId,
        created_at: i64,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.open.as_ref().filter(|open| &open.thread.id == thread) else {
            return;
        };
        let Some(saved) = find_sent_item(open, item, created_at)
            .and_then(|item| SentAttachments::from_item(item, thread))
        else {
            return;
        };
        let Some(entry) = saved.entries.into_iter().nth(ix) else {
            return;
        };
        let Some(locator) = entry.locator else { return };
        if image_format(Path::new(&locator.relative_path)).is_some() {
            return self.open_sent_pictures(item, created_at, ix, window, cx);
        }
        if plays(Path::new(&locator.relative_path)) {
            let (name, workdir) = (safe_label(&entry.name), open.workdir.clone());
            let item = Some((item.clone(), created_at));
            return self.open_video(name, locator, workdir, item, None, window, cx);
        }
        let scope = ViewerScope {
            thread: thread.clone(),
            workdir: open.workdir.clone(),
            source: ViewerSource::Sent {
                item: item.clone(),
                created_at,
            },
        };
        let load = ViewerLoad::Sent(locator, scope.workdir.clone());
        self.show_attachment_viewer(scope, safe_label(&entry.name), load, window, cx);
    }

    /// Opens a file kept with the answer of `item`, as a sent attachment.
    pub(super) fn open_answer_file(
        &mut self,
        item: &ItemId,
        created_at: i64,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if image_format(&path).is_some() {
            return self.open_answer_picture(item, created_at, path, window, cx);
        }
        let Some(open) = &self.open else { return };
        let name = safe_label(&file_name(&path.to_string_lossy()));
        if plays(&path)
            && let Some((locator, folder)) = kept_file(&path)
        {
            let item = Some((item.clone(), created_at));
            return self.open_video(name, locator, folder, item, None, window, cx);
        }
        let scope = ViewerScope {
            thread: open.thread.id.clone(),
            workdir: open.workdir.clone(),
            source: ViewerSource::Sent {
                item: item.clone(),
                created_at,
            },
        };
        self.show_attachment_viewer(scope, name, ViewerLoad::Kept(path), window, cx);
    }

    fn show_attachment_viewer(
        &mut self,
        scope: ViewerScope,
        name: String,
        source: ViewerLoad,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_attachment_previews(window, cx);
        if self.attachment_previews.has_viewer() || !scope.is_current(self) {
            return;
        }
        let sent = matches!(scope.source, ViewerSource::Sent { .. });
        let state = Rc::new(ViewerState {
            closed: Cell::new(false),
            content: RefCell::new(None),
            rich: RefCell::new(None),
        });
        let view = state.clone();
        let id = crate::dialogs::form(window, cx, move |form, window, cx| {
            let size = window.viewport_size();
            let width = (size.width - px(64.)).clamp(px(280.), px(860.));
            let height = (size.height - px(204.)).clamp(px(122.), px(570.));
            let content = if let Some(preview) = view.rich.borrow().as_ref() {
                div()
                    .h(height)
                    .w_full()
                    .child(preview.clone())
                    .into_any_element()
            } else {
                match &*view.content.borrow() {
                Some(Ok(SentPreview::Picture(picture))) => v_flex().gap_1()
                    .child(div().id("attachment-preview-image").test_support().bg(theme::palette(cx).inset)
                        .rounded(cx.theme().radius).w_full().h(height).child(
                            img(picture.frame.clone()).size_full().object_fit(ObjectFit::Contain)))
                    .child(div().text_xs().text_color(cx.theme().muted_foreground)
                        .child(format!("{} × {} px", picture.width, picture.height)))
                    .into_any_element(),
                Some(Ok(SentPreview::File { bytes })) => v_flex().id("attachment-preview-file").test_support().gap_1()
                    .child(div().text_sm().child(format!("Local file · {}", size_label(*bytes))))
                    .child(div().text_xs().text_color(cx.theme().muted_foreground)
                        .child(if sent {
                            "This viewer can’t show this file’s contents."
                        } else {
                            "This file can be attached. A preview of its contents isn't available here yet."
                        }))
                    .into_any_element(),
                Some(Err(error)) => div().id("attachment-preview-error").test_support()
                    .text_sm().child(*error).into_any_element(),
                #[cfg(unix)]
                Some(Ok(SentPreview::Rich(_))) => unreachable!("rich content is bound to its view before rendering"),
                None => div().text_sm().child("Loading local preview…").into_any_element(),
            }
            };
            let close = view.clone();
            let dismiss = view.clone();
            form.title(name.clone())
                .width(width)
                .child(content)
                .on_close(move |_, window, cx| {
                    close.closed.set(true);
                    #[cfg(target_os = "macos")]
                    if let Some(view) = close.rich.borrow().as_ref() {
                        view.update(cx, PreviewView::stop_attachment_audio);
                    }
                    #[cfg(not(target_os = "macos"))]
                    let _ = cx;
                    window.refresh();
                })
                .footer(
                    Button::new("close-attachment-preview")
                        .outline()
                        .label("Close preview")
                        .on_click(move |_, window, cx| {
                            if !dismiss.closed.replace(true) {
                                #[cfg(target_os = "macos")]
                                if let Some(view) = dismiss.rich.borrow().as_ref() {
                                    view.update(cx, PreviewView::stop_attachment_audio);
                                }
                                window.close_dialog(cx);
                                window.refresh();
                            }
                        }),
                )
        });
        let update = state.clone();
        let load = cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { source.read() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !update.closed.get()
                    && this
                        .attachment_previews
                        .viewer
                        .as_ref()
                        .is_some_and(|viewer| {
                            Rc::ptr_eq(&viewer.state, &update) && viewer.scope.is_current(this)
                        })
                {
                    #[cfg(unix)]
                    match result {
                        Ok(SentPreview::Rich(content)) => {
                            *update.rich.borrow_mut() =
                                Some(cx.new(|_| PreviewView::for_attachment(*content)));
                        }
                        other => *update.content.borrow_mut() = Some(other),
                    }
                    #[cfg(not(unix))]
                    {
                        let _ = cx;
                        *update.content.borrow_mut() = Some(result);
                    }
                    window.refresh();
                }
            });
        });
        self.attachment_previews.viewer = Some(ActiveViewer {
            scope,
            id,
            state,
            _load: load,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        ClipboardItem, ExternalPaths, FileDropEvent, Image, ImageFormat, PlatformInput,
        base::Root,
        size,
        test::{TestQueryExt as _, TestWindowExt as _},
    };

    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn verified_wav_preview_draft_and_sent_without_autoplay(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let checkout = project_dir.path().canonicalize().unwrap();
        let local = checkout.join("voice.wav");
        let changed = checkout.join("old.wav");
        let linked = checkout.join("link.wav");
        std::fs::write(&local, crate::preview_view::sample_wav()).unwrap();
        std::fs::write(&changed, crate::preview_view::sample_wav()).unwrap();
        std::os::unix::fs::symlink(&local, &linked).unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(&checkout).unwrap();
        let thread = engine
            .create_thread(&project.id, "WAV preview", Isolation::ProjectRoot)
            .unwrap();
        let other = engine
            .create_thread(&project.id, "Other", Isolation::ProjectRoot)
            .unwrap();
        let item = |name: &str, at| {
            let locator = PickedAttachment::local(&checkout.join(name), &checkout)
                .and_then(|picked| record_attachment(&picked, &checkout));
            let id = ItemId::generate();
            let detail = serde_json::json!({
                (perihelion_core::SENT_ATTACHMENTS_DETAIL_KEY): SentAttachments {
                    thread_id: thread.id.clone(),
                    message_id: id.clone(),
                    entries: vec![SentAttachment { name: name.into(), locator, captured: None }],
                    more: 0,
                }
            });
            Item {
                id,
                thread_id: thread.id.clone(),
                run_id: None,
                run_ordinal: 0,
                session_id: None,
                kind: ItemKind::UserMessage,
                text: "Audio fixture".into(),
                status: ItemStatus::Completed,
                detail: Some(detail),
                run_status: None,
                created_at: at,
            }
        };
        let old = item("old.wav", 1);
        let sent = item("voice.wav", 2);
        engine.store().insert_item(&old).unwrap();
        engine.store().insert_item(&sent).unwrap();
        std::fs::write(&changed, "not the attached WAV anymore").unwrap();
        let cache = serde_json::to_string(&SessionConfig::default()).unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &cache,
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let window = cx.open_window(size(px(1300.), px(900.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            workspace = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let workspace = workspace.unwrap();
        cx.update_window(window.into(), |_, w, app| {
            workspace.update(app, |ws, cx| ws.open_thread(&thread.id, w, cx));
            w.render_frame(app);
            w.click("attach", app);
        })
        .unwrap();
        cx.simulate_path_prompt_response(|_| Some(vec![local.clone(), linked]));
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            w.click("preview-attachment-0", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find_by_label("Play WAV").visible());
            assert_eq!(w.find("attachment-wav-forward").disabled(), Some(true));
            assert!(w.try_find("preview-external").is_none());
            assert!(w.try_find("preview-play").is_none());
            w.press("escape", app);
            w.render_frame(app);
            w.click("preview-attachment-1", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.try_find("attachment-wav-toggle").is_none());
            w.press("escape", app);
            w.render_frame(app);
            w.click(
                SharedString::from(format!("sent-attachment-{}-0", old.id)),
                app,
            );
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find("attachment-preview-error").visible());
            assert!(w.try_find("attachment-wav-toggle").is_none());
            w.press("escape", app);
            w.render_frame(app);
            w.click(
                SharedString::from(format!("sent-attachment-{}-0", sent.id)),
                app,
            );
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find_by_label("Play WAV").visible());
            assert!(w.try_find("preview-external").is_none());
            workspace.update(app, |ws, cx| ws.open_thread(&other.id, w, cx));
            w.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            assert!(!w.has_active_dialog(app));
            assert!(engine.store().list_runs(&thread.id).unwrap().is_empty());
        })
        .unwrap();
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn sent_previews_use_explicit_selection_and_survive_database_reopen(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let external_dir = tempfile::tempdir().unwrap();
        let checkout = project_dir.path().canonicalize().unwrap();
        let photo = checkout.join("fixture.png");
        let notes = checkout.join("rows.tsv");
        let outside = external_dir
            .path()
            .canonicalize()
            .unwrap()
            .join("outside.txt");
        image::RgbImage::from_pixel(56, 28, image::Rgb([16, 30, 44]))
            .save(&photo)
            .unwrap();
        std::fs::write(&notes, "Item\tPrice\nSynthetic note\t12").unwrap();
        std::fs::write(&outside, "Unrelated dummy document").unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(&checkout).unwrap();
        let first = engine
            .create_thread(&project.id, "First", Isolation::ProjectRoot)
            .unwrap();
        let other = engine
            .create_thread(&project.id, "Other", Isolation::ProjectRoot)
            .unwrap();
        let stored = |kind, text: &str, at| Item {
            id: ItemId::generate(),
            thread_id: first.id.clone(),
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            kind,
            text: text.into(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: at,
        };
        let assistant = stored(ItemKind::AssistantMessage, "Original assistant text", 1);
        let legacy = stored(
            ItemKind::UserMessage,
            "@fixture.png\n\nLegacy attachment",
            2,
        );
        engine.store().insert_item(&assistant).unwrap();
        engine.store().insert_item(&legacy).unwrap();
        let cache = serde_json::to_string(&SessionConfig::default()).unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &cache,
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let first_window = cx.open_window(size(px(1300.), px(900.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            workspace = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let workspace = workspace.unwrap();
        cx.update_window(first_window.into(), |_, w, app| {
            workspace.update(app, |ws, cx| {
                ws.open_thread(&first.id, w, cx);
                ws.agent_ix = ws
                    .agents
                    .iter()
                    .position(|agent| agent.id == "perihelion-demo")
                    .unwrap();
                let offline = &mut ws.agents[ws.agent_ix];
                // The headless scheduler cannot receive callbacks from an
                // ACP subprocess. Exercise the real Send planner up through
                // local persistence, with connection failing offline.
                offline.available = true;
                offline.launch.program = data.path().join("not-installed").to_string_lossy().into();
            });
            w.render_frame(app);
            assert!(
                w.find(SharedString::from(format!(
                    "sent-attachments-legacy-{}",
                    legacy.id
                )))
                .visible()
            );
            w.click(
                SharedString::from(format!("reply-action-{}", assistant.id)),
                app,
            );
            w.click("attach", app);
        })
        .unwrap();
        cx.simulate_path_prompt_response(|_| {
            Some(vec![photo.clone(), notes.clone(), outside.clone()])
        });
        cx.run_until_parked();
        cx.update_window(first_window.into(), |_, w, app| {
            workspace.update(app, |ws, cx| {
                assert_eq!(ws.attachment_origins.len(), 2);
                ws.composer.update(cx, |editor, cx| {
                    editor.set_value("Sent with local fixtures", w, cx)
                });
                let draft = ws.current_draft(cx);
                let queued = ws.queue.push_draft(first.id.clone(), draft.clone());
                ws.queue.pause(first.id.clone());
                ws.clear_composer(w, cx);
                ws.open_thread(&other.id, w, cx);
                assert!(ws.current_draft(cx).is_empty());
                ws.open_thread(&first.id, w, cx);
                ws.edit_queued(queued, w, cx);
                assert_eq!(ws.current_draft(cx), draft);
            });
            w.render_frame(app);
            assert!(w.find_by_label("Preview fixture.png").visible());
            assert!(engine.store().list_runs(&first.id).unwrap().is_empty());
            w.click("send", app);
        })
        .unwrap();

        let sent = (0..400)
            .find_map(|_| {
                cx.run_until_parked();
                let result = engine
                    .store()
                    .list_items(&first.id)
                    .unwrap()
                    .into_iter()
                    .find(|item| {
                        item.kind == ItemKind::UserMessage
                            && item.text.ends_with("Sent with local fixtures")
                    });
                let settled = engine
                    .store()
                    .list_runs(&first.id)
                    .unwrap()
                    .iter()
                    .any(|run| run.status != perihelion_core::RunStatus::Running);
                if !settled || result.is_none() {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                result
            })
            .expect("explicit composer send created a user item");
        let attachments = SentAttachments::from_item(&sent, &first.id).unwrap();
        assert!(attachments.entries[0].locator.is_some());
        assert!(attachments.entries[1].locator.is_some());
        assert_eq!(attachments.entries[2].name, "outside.txt");
        assert!(attachments.entries[2].locator.is_none());
        assert_eq!(
            perihelion_core::ReplyContext::from_detail(sent.detail.as_ref())
                .unwrap()
                .source_id,
            assistant.id
        );
        let mut wrong_role = sent.clone();
        wrong_role.kind = ItemKind::AssistantMessage;
        assert!(SentAttachments::from_item(&wrong_role, &first.id).is_none());

        let copied = engine
            .store()
            .copy_items_for_fork(&first.id, &sent.id, &other.id)
            .unwrap();
        let copied_sent = copied.iter().find(|item| item.text == sent.text).unwrap();
        assert!(SentAttachments::from_item(copied_sent, &other.id).is_none());

        // A different workspace instance reads only SQLite, not the first
        // window's selected files or thumbnail cache.
        let restored_engine = Engine::open(data.path()).unwrap();
        let mut restored = None;
        let second_window = cx.open_window(size(px(1300.), px(900.)), |window, app| {
            let entity = app
                .new(|cx| Workspace::new(restored_engine.clone(), data.path().into(), window, cx));
            restored = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let restored = restored.unwrap();
        let photo_chip = format!("sent-attachment-{}-0", sent.id);
        let table_chip = format!("sent-attachment-{}-1", sent.id);
        let external_chip = format!("sent-attachment-{}-2", sent.id);
        let sent_marker = SharedString::from(format!("marker-{}", sent.id));
        let run_count = engine.store().list_runs(&first.id).unwrap().len();
        cx.update_window(second_window.into(), |_, w, app| {
            restored.update(app, |ws, cx| {
                ws.open_thread(&first.id, w, cx);
                ws.composer
                    .update(cx, |editor, cx| editor.set_value("Keep editing", w, cx));
            });
            w.render_frame(app);
            // The bundled mock may stream enough output for the sent row to
            // be above the viewport. Use the real transcript marker to find it.
            if w.try_find(SharedString::from(photo_chip.clone()))
                .is_none_or(|el| !el.visible())
            {
                w.click(sent_marker.clone(), app);
            }
        })
        .unwrap();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(350));
        cx.run_until_parked();
        cx.update_window(second_window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find(SharedString::from(external_chip.clone())).visible());
            assert!(
                w.try_find_by_label("Preview sent attachment outside.txt")
                    .is_none()
            );
            assert!(
                w.find_by_label("Preview sent attachment fixture.png")
                    .visible()
            );
            w.click(SharedString::from(photo_chip.clone()), app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(second_window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find("attachment-preview-image").visible());
            w.press("escape", app);
            assert!(!w.has_active_dialog(app));
            assert_eq!(restored.read(app).current_draft(app).text, "Keep editing");
            assert!(restored.read(app).current_draft(app).files.is_empty());
            w.click(SharedString::from(table_chip.clone()), app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(second_window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find("preview-data-table").visible());
            assert!(w.try_find("preview-pick").is_none());
            assert!(w.try_find("preview-mention").is_none());
            assert!(w.try_find("preview-external").is_none());
            // A pending result or open dialog cannot survive a thread switch.
            restored.update(app, |ws, cx| ws.open_thread(&other.id, w, cx));
            w.render_frame(app);
            assert!(
                w.try_find_by_label("Preview sent attachment fixture.png")
                    .is_none()
            );
        })
        .unwrap();
        cx.run_until_parked();
        std::fs::remove_file(&photo).unwrap();
        cx.update_window(second_window.into(), |_, w, app| {
            assert!(!w.has_active_dialog(app));
            restored.update(app, |ws, cx| ws.open_thread(&first.id, w, cx));
            w.render_frame(app);
            w.click(SharedString::from(photo_chip.clone()), app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(second_window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find("attachment-preview-error").visible());
            assert!(w.try_find("attachment-preview-image").is_none());
            assert_eq!(restored.read(app).current_draft(app).text, "Keep editing");
            assert_eq!(
                engine.store().list_runs(&first.id).unwrap().len(),
                run_count
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn previews_picked_pasted_and_dropped_files_without_sending(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let picture = root.join("preview screenshot.png");
        let plain = root.join("notes.txt");
        #[cfg(target_os = "macos")]
        let pdf = root.join("two-pages.pdf");
        let broken = root.join("broken.png");
        image::RgbImage::from_pixel(42, 21, image::Rgb([24, 56, 100]))
            .save(&picture)
            .unwrap();
        std::fs::write(&plain, "only synthetic notes").unwrap();
        std::fs::write(&broken, "not an image").unwrap();
        #[cfg(target_os = "macos")]
        std::fs::write(&pdf, crate::preview_view::sample_pdf()).unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(&root).unwrap();
        let first = engine
            .create_thread(&project.id, "First", Isolation::ProjectRoot)
            .unwrap();
        let other = engine
            .create_thread(&project.id, "Other", Isolation::ProjectRoot)
            .unwrap();
        let cache = serde_json::to_string(&SessionConfig::default()).unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &cache,
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let window = cx.open_window(size(px(1300.), px(900.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            workspace = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let workspace = workspace.unwrap();
        cx.update_window(window.into(), |_, w, app| {
            workspace.update(app, |this, cx| {
                this.open_thread(&first.id, w, cx);
                this.composer
                    .update(cx, |state, cx| state.set_value("Keep this draft", w, cx));
            });
            w.click("attach", app);
        })
        .unwrap();
        assert!(cx.did_prompt_for_paths());
        let files = vec![
            picture.clone(),
            plain.clone(),
            #[cfg(target_os = "macos")]
            pdf.clone(),
        ];
        cx.simulate_path_prompt_response(|_| Some(files));
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find_by_label("Preview preview screenshot.png").visible());
            assert!(w.find_by_label("Remove preview screenshot.png").visible());
            assert_eq!(
                workspace.read(app).attached_files,
                [
                    "preview screenshot.png",
                    "notes.txt",
                    #[cfg(target_os = "macos")]
                    "two-pages.pdf",
                ]
            );
            assert!(
                workspace.read(app).attachment_previews.thumbnails["preview screenshot.png"]
                    .is_ok()
            );
            w.click("preview-attachment-0", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find("attachment-preview-image").visible());
            w.press("escape", app);
            assert!(!w.has_active_dialog(app));
            // This also proves the dialog did not change the draft or queue.
            assert_eq!(
                workspace.read(app).current_draft(app).text,
                "Keep this draft"
            );
            w.click("preview-attachment-1", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            #[cfg(unix)]
            assert!(w.find("preview-code-lines").visible());
            #[cfg(not(unix))]
            assert!(w.find("attachment-preview-file").visible());
            w.click("close-attachment-preview", app);
            #[cfg(target_os = "macos")]
            w.click("preview-attachment-2", app);
        })
        .unwrap();
        #[cfg(target_os = "macos")]
        {
            cx.run_until_parked();
            cx.update_window(window.into(), |_, w, app| {
                w.render_frame(app);
                assert!(w.find("preview-pdf-rendered").visible());
                assert!(w.try_find("preview-external").is_none());
                w.click("pdf-next", app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window.into(), |_, w, app| {
                w.render_frame(app);
                assert!(w.find("preview-pdf-rendered").visible());
                assert_eq!(w.find("pdf-next").disabled(), Some(true));
                w.click("close-attachment-preview", app);
                w.render_frame(app);
                w.click("detach-2", app);
            })
            .unwrap();
        }
        cx.update_window(window.into(), |_, w, app| {
            let pos = w.find("attach").bounds().center();
            let paths = ExternalPaths(vec![broken.clone()].into());
            let _ = w.dispatch_event(
                PlatformInput::FileDrop(FileDropEvent::Entered {
                    position: pos,
                    paths,
                }),
                app,
            );
            let _ = w.dispatch_event(
                PlatformInput::FileDrop(FileDropEvent::Submit { position: pos }),
                app,
            );
            w.render_frame(app);
            assert!(
                workspace
                    .read(app)
                    .attached_files
                    .contains(&"broken.png".into())
            );
            w.click("preview-attachment-2", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.find("attachment-preview-error").visible());
            w.click("close-attachment-preview", app);
            w.click("detach-2", app);
            assert!(
                !workspace
                    .read(app)
                    .attached_files
                    .contains(&"broken.png".into())
            );
            let clip = Image::from_bytes(ImageFormat::Png, std::fs::read(&picture).unwrap());
            app.write_to_clipboard(ClipboardItem::new_image(&clip));
            workspace.update(app, |this, cx| {
                this.composer.update(cx, |state, cx| state.focus(w, cx))
            });
            w.press(
                if cfg!(target_os = "macos") {
                    "cmd-v"
                } else {
                    "ctrl-v"
                },
                app,
            );
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            let pasted = workspace.read(app).attached_files[2].clone();
            assert!(
                Path::new(&pasted)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("pasted-")
            );
            assert!(workspace.read(app).attachment_previews.thumbnails[&pasted].is_ok());
            #[cfg(unix)]
            assert!(
                record_attachment(&workspace.read(app).attachment_origins[&pasted], &root,)
                    .is_some()
            );
            workspace.update(app, |this, cx| {
                this.open_thread(&other.id, w, cx);
                assert!(this.current_draft(cx).files.is_empty());
                this.open_thread(&first.id, w, cx);
                assert_eq!(this.current_draft(cx).text, "Keep this draft");
                assert!(this.attached_files.contains(&pasted));
            });
            w.render_frame(app);
            w.click("detach-2", app);
            assert_eq!(
                workspace.read(app).attached_files,
                ["preview screenshot.png", "notes.txt"]
            );
            assert!(engine.store().list_runs(&first.id).unwrap().is_empty());
            std::fs::remove_file(root.join(pasted)).unwrap();
        })
        .unwrap();
    }
}
