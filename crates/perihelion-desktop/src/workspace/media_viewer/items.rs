//! What the viewer shows for each kind of picture in a chat, and when it has to
//! close because the chat moved on.

use super::super::composer_attachments::{KEPT_GONE, find_sent_item, kept_file};
use super::super::snapshot_card::PictureAt;
use super::*;
use crate::attachment_preview::{image_format, picture_bytes, read_sent_bytes};
use perihelion_core::SentAttachments;
use perihelion_core::assistant_image::{OwnedAssistantImage, TOOL_IMAGES, TOOL_IMAGES_KEY};
use std::path::Path;

/// Where a viewer's pictures are: it closes once they are no longer there.
pub(in crate::workspace) struct MediaScope {
    pub(super) thread: ThreadId,
    pub(super) workdir: PathBuf,
    /// The message or tool call of the pictures; `None` for the draft's.
    item: Option<(ItemId, i64)>,
}

/// A diagram, in the viewer's frame.
pub(crate) fn open_diagram(view: AnyView, window: &mut Window, cx: &mut App) {
    let item = MediaItem::new("Mermaid diagram", Content::Diagram(view));
    show(vec![item], 0, None, None, window, cx);
}

impl Workspace {
    fn media_scope(&self, item: Option<(ItemId, i64)>) -> Option<MediaScope> {
        let open = self.open.as_ref()?;
        Some(MediaScope {
            thread: open.thread.id.clone(),
            workdir: open.workdir.clone(),
            item,
        })
    }

    pub(in crate::workspace) fn media_is_current(&self, viewer: &MediaViewer) -> bool {
        let Some(scope) = &viewer.scope else {
            return true;
        };
        let Some(open) = self.open.as_ref().filter(|open| {
            self.panel == Panel::Chat
                && open.thread.id == scope.thread
                && open.workdir == scope.workdir
        }) else {
            return false;
        };
        match &scope.item {
            Some((item, created_at)) => find_sent_item(open, item, *created_at).is_some(),
            None => (viewer.items.get(viewer.index))
                .and_then(|item| item.draft.as_ref())
                .is_some_and(|file| self.attached_files.contains(file)),
        }
    }

    pub(super) fn show_media(
        &mut self,
        items: Vec<MediaItem>,
        index: usize,
        item: Option<(ItemId, i64)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_attachment_previews(window, cx);
        if items.is_empty() || self.attachment_previews.has_viewer() {
            return;
        }
        let Some(scope) = self.media_scope(item) else {
            return;
        };
        let workspace = Some(cx.weak_entity());
        let shown = show(items, index, workspace, Some(scope), window, cx);
        self.attachment_previews.set_media(shown);
    }

    /// The draft's pictures, at `file`.
    pub(in crate::workspace) fn open_draft_pictures(
        &mut self,
        file: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let workdir = open.workdir.clone();
        let files: Vec<String> = (self.attached_files.iter())
            .filter(|file| image_format(Path::new(file)).is_some())
            .cloned()
            .collect();
        let index = files.iter().position(|f| f == file).unwrap_or_default();
        let items = files
            .into_iter()
            .map(|file| {
                let path = workdir.join(&file);
                let source =
                    (self.attachment_origins.get(&file)).and_then(|origin| origin.snap.clone());
                let snap = source.map(|source| {
                    let at = PictureAt::Draft(path.clone());
                    self.snapshot_shown(source, Some(at), cx)
                });
                let read = path.clone();
                let mut item = MediaItem::new(
                    super::super::composer_attachments::file_name(&file),
                    Content::Picture(Arc::new(move || picture_bytes(&read))),
                );
                item.path = Some((path, workdir.clone()));
                item.snap = snap;
                item.draft = Some(file);
                item
            })
            .collect();
        self.show_media(items, index, None, window, cx);
    }

    /// The pictures of the sent message `item`, at its attachment `ix`.
    pub(in crate::workspace) fn open_sent_pictures(
        &mut self,
        item: &ItemId,
        created_at: i64,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let (thread, workdir) = (open.thread.id.clone(), open.workdir.clone());
        let Some(saved) = find_sent_item(open, item, created_at)
            .and_then(|item| SentAttachments::from_item(item, &thread))
        else {
            return;
        };
        let (mut items, mut index) = (Vec::new(), 0);
        for (at, entry) in saved.entries.into_iter().enumerate() {
            let Some(locator) = entry.locator else {
                continue;
            };
            if image_format(Path::new(&locator.relative_path)).is_none() {
                continue;
            }
            if at == ix {
                index = items.len();
            }
            let snap = entry.captured.as_ref().map(|from| {
                let source = self.sent_capture(item, at, from);
                let at = PictureAt::Sent(locator.clone(), workdir.clone());
                self.snapshot_shown(source, Some(at), cx)
            });
            let (read, dir) = (locator, workdir.clone());
            let mut media = MediaItem::new(
                super::super::composer_attachments::safe_label(&entry.name),
                Content::Picture(Arc::new(move || read_sent_bytes(&read, &dir))),
            );
            media.snap = snap;
            items.push(media);
        }
        let item = Some((item.clone(), created_at));
        self.show_media(items, index, item, window, cx);
    }

    /// A picture kept with the answer of the question `item`.
    pub(in crate::workspace) fn open_answer_picture(
        &mut self,
        item: &ItemId,
        created_at: i64,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = super::super::composer_attachments::file_name(&path.to_string_lossy());
        let read = move || {
            let (locator, folder) = kept_file(&path).ok_or(KEPT_GONE)?;
            read_sent_bytes(&locator, &folder)
        };
        let picture = MediaItem::new(
            super::super::composer_attachments::safe_label(&name),
            Content::Picture(Arc::new(read)),
        );
        let item = Some((item.clone(), created_at));
        self.show_media(vec![picture], 0, item, window, cx);
    }

    /// The pictures the reply of `item` holds, at `item`.
    pub(in crate::workspace) fn open_reply_picture(
        &mut self,
        item: &ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let Some(chosen) = open.items.iter().find(|i| &i.id == item) else {
            return;
        };
        let (mut items, mut index) = (Vec::new(), 0);
        let same_reply = |other: &&Item| {
            other.id == chosen.id || chosen.run_id.is_some() && other.run_id == chosen.run_id
        };
        for other in open.items.iter().filter(same_reply) {
            let Some(owner) = OwnedAssistantImage::from_item(other, &open.thread.id)
                .filter(|owner| owner.dimensions.is_some())
            else {
                continue;
            };
            if other.id == chosen.id {
                index = items.len();
            }
            let engine = self.engine.clone();
            let read = move || {
                png_of(
                    engine.store().assistant_image(&owner).ok().flatten(),
                    &owner,
                )
            };
            items.push(MediaItem::new(
                "Assistant image",
                Content::Picture(Arc::new(read)),
            ));
        }
        let item = Some((chosen.id.clone(), chosen.created_at));
        self.show_media(items, index, item, window, cx);
    }

    /// The pictures the tool call of `item` returned, at `ix`.
    pub(in crate::workspace) fn open_tool_pictures(
        &mut self,
        item: &ItemId,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let Some(item) = open.items.iter().find(|i| &i.id == item) else {
            return;
        };
        let count = item
            .detail
            .as_ref()
            .and_then(|d| d[TOOL_IMAGES_KEY].as_array())
            .map_or(0, |names| names.len().min(TOOL_IMAGES));
        let items = (0..count)
            .map(|at| {
                let (engine, id) = (self.engine.clone(), item.id.clone());
                let read = move || {
                    let image = engine.store().tool_image(&id, at).ok().flatten();
                    let image = image.ok_or("Image preview unavailable")?;
                    Ok(image.bytes.to_vec())
                };
                let mut media =
                    MediaItem::new("Tool output image", Content::Picture(Arc::new(read)));
                media.save_button = true;
                media
            })
            .collect();
        let item = Some((item.id.clone(), item.created_at));
        self.show_media(items, ix, item, window, cx);
    }
}

/// A reply's picture, kept as pixels, as a PNG.
fn png_of(pixels: Option<Vec<u8>>, owner: &OwnedAssistantImage) -> PreviewResult<Vec<u8>> {
    const GONE: &str = "Image preview unavailable";
    let size = owner.dimensions.ok_or(GONE)?;
    let pixels = pixels
        .filter(|p| Some(p.len()) == size.byte_len())
        .ok_or(GONE)?;
    let picture = image::RgbaImage::from_raw(size.width, size.height, pixels).ok_or(GONE)?;
    let mut png = std::io::Cursor::new(Vec::new());
    picture
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|_| GONE)?;
    Ok(png.into_inner())
}
