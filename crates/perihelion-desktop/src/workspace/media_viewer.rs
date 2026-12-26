//! A picture over a dark backdrop, without a dialog's frame (T3 Code's
//! `ExpandedImageDialog.tsx`, MIT). The kit's dialog underneath keeps the focus,
//! Escape and the modal layer; the viewer draws itself over the whole window.

mod items;

use std::sync::Arc;

use gpui_kit::{
    AnyView, ClipboardItem, FocusHandle, FontWeight, Image, ImageFormat, Role, Task, WeakEntity,
    anchored,
    base::TestSupportExt as _,
    component::{
        WindowExt as _, button::ButtonCustomVariant, dialog::DialogEntrance, dialog::DialogId,
    },
    deferred, point,
};

use super::snapshot_card::{Shown, data_view, details};
use super::*;
use crate::attachment_preview::{Picture, PreviewResult, picture_of};
use crate::menus::{self, Entry};

pub(super) use items::MediaScope;
pub(crate) use items::open_diagram;

/// The longest side decoded for the viewer: the limit of a preview, so zooming
/// in shows the picture's own pixels.
const VIEW_SIDE: u32 = 8_192;
const HEADER: f32 = 36.;
const NAV_SPACE: f32 = 96.;
const BAD_PICTURE: &str = "Image is unreadable or exceeds the preview limits.";

/// Reads a picture's file, off the UI thread.
pub(super) type Read = Arc<dyn Fn() -> PreviewResult<Vec<u8>> + Send + Sync>;

pub(super) enum Content {
    Picture(Read),
    /// A diagram with its own zoom and pan.
    Diagram(AnyView),
}

pub(super) struct MediaItem {
    pub(super) name: SharedString,
    pub(super) content: Content,
    /// The file and the chat's folder it is under, when it is one the user can
    /// be shown the path of.
    pub(super) path: Option<(PathBuf, PathBuf)>,
    /// The buttons of a SnapShot.
    pub(super) snap: Option<Shown>,
    /// The name it has in the draft, for one that is in the draft.
    pub(super) draft: Option<String>,
    /// Its own Save button, as a tool's picture has.
    pub(super) save_button: bool,
}

impl MediaItem {
    pub(super) fn new(name: impl Into<SharedString>, content: Content) -> Self {
        Self {
            name: name.into(),
            content,
            path: None,
            snap: None,
            draft: None,
            save_button: false,
        }
    }
}

struct Loaded {
    picture: Picture,
    bytes: Arc<Vec<u8>>,
    format: image::ImageFormat,
}

pub(super) struct MediaViewer {
    items: Vec<MediaItem>,
    index: usize,
    workspace: Option<WeakEntity<Workspace>>,
    scope: Option<MediaScope>,
    focus: FocusHandle,
    loaded: Option<PreviewResult<Loaded>>,
    load: Task<()>,
    /// The accessibility data of a SnapShot is shown in the picture's place.
    data: bool,
    /// A press that began on the empty area: released there too, it closes.
    empty_press: bool,
    pub(super) closed: bool,
}

/// What a picture of `bytes` decodes to, within the preview limits.
fn read_loaded(read: &Read) -> PreviewResult<Loaded> {
    let bytes = Arc::new(read()?);
    let format = image::guess_format(&bytes).map_err(|_| BAD_PICTURE)?;
    let picture = picture_of(bytes.to_vec(), format, VIEW_SIDE)?;
    Ok(Loaded {
        picture,
        bytes,
        format,
    })
}

fn clipboard_format(format: image::ImageFormat) -> Option<ImageFormat> {
    Some(match format {
        image::ImageFormat::Png => ImageFormat::Png,
        image::ImageFormat::Jpeg => ImageFormat::Jpeg,
        image::ImageFormat::WebP => ImageFormat::Webp,
        image::ImageFormat::Gif => ImageFormat::Gif,
        image::ImageFormat::Bmp => ImageFormat::Bmp,
        _ => return None,
    })
}

fn extension(format: image::ImageFormat) -> &'static str {
    format.extensions_str().first().copied().unwrap_or("png")
}

/// The button of the media overlay: white on a dark disc, whatever the theme.
fn media_button(id: impl Into<SharedString>, icon: IconName, label: &str, cx: &App) -> Button {
    let white = gpui_kit::white();
    let black = gpui_kit::black();
    Button::new(id.into())
        .custom(
            ButtonCustomVariant::new(cx)
                .color(black.opacity(0.65))
                .foreground(white)
                .hover_foreground(white)
                .hover(black.opacity(0.85))
                .active(black),
        )
        .icon(icon)
        .accessibility_label(label.to_owned())
        .tooltip(label.to_owned())
}

/// Opens `items` over everything, at `index`.
pub(super) fn show(
    items: Vec<MediaItem>,
    index: usize,
    workspace: Option<WeakEntity<Workspace>>,
    scope: Option<MediaScope>,
    window: &mut Window,
    cx: &mut App,
) -> (DialogId, Entity<MediaViewer>) {
    let viewer = cx.new(|cx| {
        cx.on_release_in(window, |viewer: &mut MediaViewer, window, _| {
            viewer.release(window)
        })
        .detach();
        let mut viewer = MediaViewer {
            index: index.min(items.len().saturating_sub(1)),
            items,
            workspace,
            scope,
            focus: cx.focus_handle(),
            loaded: None,
            load: Task::ready(()),
            data: false,
            empty_press: false,
            closed: false,
        };
        viewer.load(window, cx);
        viewer
    });
    let (shown, focus) = (viewer.clone(), viewer.read(cx).focus.clone());
    let id = window.open_dialog(cx, move |dialog, _, _| {
        let (cancel, closed, shown) = (shown.clone(), shown.clone(), shown.clone());
        // The surface has no size: the viewer draws over the window itself.
        dialog
            .title("Expanded image preview")
            .w(px(0.))
            .p_0()
            .border_0()
            .bg(gpui_kit::transparent_black())
            .shadow_none()
            .overlay(false)
            .overlay_closable(false)
            .close_button(false)
            .entrance(DialogEntrance::None)
            .on_cancel(move |_, window, cx| cancel.update(cx, |v, cx| v.escape(window, cx)))
            .on_close(move |_, _, cx| closed.update(cx, |v, _| v.closed = true))
            .child(deferred(anchored().position(point(px(0.), px(0.))).child(shown)).priority(1))
    });
    window.defer(cx, move |window, cx| window.focus(&focus, cx));
    (id, viewer)
}

impl MediaViewer {
    fn release(&mut self, window: &mut Window) {
        if let Some(Ok(loaded)) = self.loaded.take() {
            let _ = window.drop_image(loaded.picture.frame);
        }
    }

    /// Reads the picture at `index`, dropping the one on show.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release(window);
        self.data = false;
        let Some(Content::Picture(read)) = self.items.get(self.index).map(|item| &item.content)
        else {
            self.load = Task::ready(());
            return;
        };
        let read = read.clone();
        self.load = cx.spawn_in(window, async move |this, cx| {
            let loaded = cx.background_spawn(async move { read_loaded(&read) }).await;
            let _ = this.update(cx, |this, cx| {
                this.loaded = Some(loaded);
                cx.notify();
            });
        });
    }

    /// Escape: true closes the viewer.
    fn escape(&mut self, _: &mut Window, _: &mut Context<Self>) -> bool {
        true
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.closed {
            self.closed = true;
            window.close_dialog(cx);
        }
    }

    fn navigate(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.items.len();
        if count <= 1 {
            return;
        }
        self.index = (self.index as isize + step).rem_euclid(count as isize) as usize;
        self.load(window, cx);
        cx.notify();
    }

    fn key(&mut self, event: &gpui_kit::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke.modifiers;
        if keys.control || keys.platform || keys.alt {
            return;
        }
        match event.keystroke.key.as_str() {
            "left" if self.items.len() > 1 => self.navigate(-1, window, cx),
            "right" if self.items.len() > 1 => self.navigate(1, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn fail(&self, context: &'static str, error: String, cx: &mut Context<Self>) {
        if let Some(workspace) = &self.workspace {
            let _ = workspace.update(cx, |this, cx| {
                this.fail(context, error);
                cx.notify();
            });
        }
    }

    /// Saves the picture where the user says.
    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(loaded)) = &self.loaded else {
            return;
        };
        let bytes = loaded.bytes.clone();
        let name = match &self.items[self.index].path {
            Some((path, _)) => path.file_name().map(|n| n.to_string_lossy().into_owned()),
            None => None,
        }
        .unwrap_or_else(|| format!("image.{}", extension(loaded.format)));
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let folder = home
            .map(|home| home.join("Downloads"))
            .filter(|folder| folder.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let chosen = cx.prompt_for_new_path(&folder, Some(&name));
        cx.spawn(async move |this, cx| {
            let written = match chosen.await {
                Ok(Ok(Some(target))) => cx
                    .background_spawn(async move { std::fs::write(target, &*bytes) })
                    .await
                    .map_err(|error| error.to_string()),
                Ok(Err(error)) => Err(error.to_string()),
                _ => return,
            };
            if let Err(error) = written {
                let _ = this.update(cx, |this, cx| {
                    this.fail("Couldn't save the image", error, cx)
                });
            }
        })
        .detach();
    }

    /// T3 Code's media menu, with the rows that apply here.
    fn menu(&self, owner: &WeakEntity<Self>) -> Vec<Entry> {
        let item = &self.items[self.index];
        let mut rows = Vec::new();
        let ready = matches!(self.loaded, Some(Ok(_)));
        if let Some((path, root)) = &item.path {
            rows.push(Entry::copy("Copy full path", path.display().to_string()));
            if let Ok(relative) = path.strip_prefix(root) {
                rows.push(Entry::copy(
                    "Copy relative path",
                    relative.display().to_string(),
                ));
            }
        }
        let save = owner.clone();
        rows.push(Entry::new("Save image").disabled(!ready).run(move |_, cx| {
            let _ = save.update(cx, |this, cx| this.save(cx));
        }));
        if let Some(Ok(loaded)) = &self.loaded
            && let Some(format) = clipboard_format(loaded.format)
        {
            let bytes = loaded.bytes.clone();
            rows.push(Entry::new("Copy image").run(move |_, cx| {
                let image = Image::from_bytes(format, bytes.to_vec());
                cx.write_to_clipboard(ClipboardItem::new_image(&image));
            }));
        }
        if let Some((path, _)) = &item.path {
            let (owner, path) = (owner.clone(), path.clone());
            rows.push(Entry::new("Copy file").run(move |_, cx| {
                let copied = crate::file_clipboard::copy_file(path.clone(), cx);
                let owner = owner.clone();
                cx.spawn(async move |cx| {
                    if let Err(error) = copied.await {
                        let _ = owner.update(cx, |this, cx| {
                            this.fail("Couldn't copy the file", error, cx)
                        });
                    }
                })
                .detach();
            }));
        }
        rows
    }

    /// The name and the buttons above the picture.
    fn header(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let item = &self.items[self.index];
        let count = self.items.len();
        let name: SharedString = if count > 1 {
            format!("{} ({}/{count})", item.name, self.index + 1).into()
        } else {
            item.name.clone()
        };
        let mut bar = h_flex().h(px(HEADER)).w_full().gap_2().child(
            div()
                .id("media-name")
                .test_support()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(gpui_kit::white().opacity(0.9))
                .role(Role::Status)
                .aria_label(name.clone())
                .child(name),
        );
        if let Some(shown) = item.snap.clone() {
            bar = bar.child(match details(&shown.source) {
                Some((_, json)) => {
                    let label = match (self.data, json) {
                        (true, _) => "Show screenshot",
                        (false, true) => "Show accessibility JSON",
                        (false, false) => "Show extracted text",
                    };
                    let icon = if self.data {
                        IconName::Image
                    } else {
                        IconName::FileText
                    };
                    media_button("snapshot-view-toggle", icon, label, cx)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.data = !this.data;
                            cx.notify();
                        }))
                        .into_any_element()
                }
                None => on_disc(shown.contents_button("viewer").into_any_element()),
            });
            if let Some(copy) = shown.copy_button("viewer") {
                bar = bar.child(on_disc(copy.into_any_element()));
            }
        }
        if item.save_button {
            bar = bar.child(
                media_button("save-tool-image", IconName::Download, "Save image…", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            );
        }
        bar.child(
            media_button(
                "close-attachment-preview",
                IconName::X,
                "Close image preview",
                cx,
            )
            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
        )
        .into_any_element()
    }

    /// The picture, fitted into `max`, or why there is none.
    fn body(
        &mut self,
        max: (f32, f32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, f32) {
        let item = &self.items[self.index];
        if let Content::Diagram(view) = &item.content {
            let card = div()
                .p_3()
                .rounded_lg()
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .child(view.clone());
            return (card.into_any_element(), max.0.min(1250.));
        }
        if self.data
            && let Some(shown) = &item.snap
        {
            let (width, height) = (max.0.min(672.), max.1.min(640.));
            let view = data_view("viewer", &shown.source, px(height), window, cx)
                .w(px(width))
                .h(px(height))
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground);
            return (view.into_any_element(), width);
        }
        let message = |id: &'static str, text: &'static str| {
            v_flex()
                .id(id)
                .test_support()
                .h(px(192.))
                .w(px(max.0.min(512.)))
                .items_center()
                .justify_center()
                .p_6()
                .rounded_lg()
                .bg(gpui_kit::black())
                .text_sm()
                .text_color(gpui_kit::white())
                .child(text)
                .into_any_element()
        };
        match &self.loaded {
            None => (
                message("attachment-preview-loading", "Loading local preview…"),
                max.0.min(512.),
            ),
            Some(Err(error)) => (message("attachment-preview-error", error), max.0.min(512.)),
            Some(Ok(loaded)) => {
                let picture = &loaded.picture;
                let fit = (max.0 / picture.width as f32)
                    .min(max.1 / picture.height as f32)
                    .min(1.);
                let (width, height) = (picture.width as f32 * fit, picture.height as f32 * fit);
                let owner = cx.weak_entity();
                let view = div()
                    .id("attachment-preview-image")
                    .test_support()
                    .w(px(width))
                    .h(px(height))
                    .rounded_lg()
                    .overflow_hidden()
                    .role(Role::Image)
                    .aria_label(item.name.clone())
                    .bg(cx.theme().background)
                    .child(img(picture.frame.clone()).w(px(width)).h(px(height)))
                    .context_menu(move |menu, window, cx| {
                        let Some(rows) = owner.upgrade().map(|v| v.read(cx).menu(&owner)) else {
                            return menu;
                        };
                        menus::fill(menu, &rows, window, cx)
                    });
                (view.into_any_element(), width)
            }
        }
    }
}

/// A button of the theme's, on a dark disc as the other media buttons are.
fn on_disc(button: AnyElement) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(gpui_kit::black().opacity(0.65))
        .text_color(gpui_kit::white())
        .child(button)
        .into_any_element()
}

impl Render for MediaViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = window.viewport_size();
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let max = (
            (w * 0.92 - if w >= 640. { NAV_SPACE } else { 0. }).max(1.),
            (h * 0.86).min(h - 160.).max(1.),
        );
        let header = self.header(cx);
        let (body, width) = self.body(max, window, cx);
        let column = v_flex()
            .id("media-column")
            .occlude()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(width.max(224.).min(max.0.max(224.))))
                    .child(header),
            )
            .child(body);
        let nav =
            |id: &'static str, icon, label: &'static str, step: isize, cx: &mut Context<Self>| {
                div()
                    .occlude()
                    .child(media_button(id, icon, label, cx).on_click(
                        cx.listener(move |this, _, window, cx| this.navigate(step, window, cx)),
                    ))
            };
        let many = self.items.len() > 1;
        h_flex()
            .id("media-viewer")
            .test_support()
            .track_focus(&self.focus)
            .key_context("MediaViewer")
            .on_key_down(cx.listener(Self::key))
            .w(size.width)
            .h(size.height)
            .justify_between()
            .items_center()
            .px_4()
            .bg(gpui_kit::black().opacity(0.75))
            // A press that starts and ends on the empty area closes.
            .on_mouse_down(
                gpui_kit::MouseButton::Left,
                cx.listener(|this, _, _, _| this.empty_press = true),
            )
            .on_mouse_up(
                gpui_kit::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if std::mem::take(&mut this.empty_press) {
                        this.close(window, cx);
                    }
                }),
            )
            .child(div().w(px(32.)).when(many, |side| {
                side.child(nav(
                    "media-previous",
                    IconName::ChevronLeft,
                    "Previous media",
                    -1,
                    cx,
                ))
            }))
            .child(column)
            .child(div().w(px(32.)).when(many, |side| {
                side.child(nav(
                    "media-next",
                    IconName::ChevronRight,
                    "Next media",
                    1,
                    cx,
                ))
            }))
    }
}

#[cfg(test)]
mod tests;
