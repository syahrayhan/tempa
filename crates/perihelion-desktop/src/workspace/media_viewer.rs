//! A picture over a dark backdrop, without a dialog's frame (T3 Code's
//! `ExpandedImageDialog.tsx`, MIT). The kit's dialog underneath keeps the focus,
//! Escape and the modal layer; the viewer draws itself over the whole window.

mod draw;
mod edit;
mod items;
mod video;
mod zoom;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{
    AnyView, ClipboardItem, FocusHandle, FontWeight, Image, ImageFormat, Role, Task, WeakEntity,
    anchored,
    base::TestSupportExt as _,
    component::{
        WindowExt as _, button::ButtonCustomVariant, dialog::DialogEntrance, dialog::DialogId,
    },
    point,
};

use super::snapshot_card::{Shown, data_view, details};
use super::*;
use crate::attachment_preview::{Picture, PreviewResult, picture_bytes, picture_of};
use crate::menus::{self, Entry};
use zoom::{Camera, Frame};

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
    /// Makes the copy the player is given.
    Video(video::Copying),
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
    /// The copy of the video on show, once it is made.
    video: Option<Result<video::Video, SharedString>>,
    load: Task<()>,
    camera: Camera,
    /// The window the camera was set for: another size fits the picture again.
    fitted_for: (f32, f32),
    /// The fitted picture, as the last frame drew it.
    frame: Option<Frame>,
    /// Where the picture is on screen.
    bounds: Rc<Cell<gpui_kit::Bounds<Pixels>>>,
    /// The drawing on the picture, while it is drawn on.
    edit: Option<edit::Edit>,
    /// A copy of the picture is on its way into the draft.
    attaching: bool,
    /// Where a drag that pans began, and whether it has moved.
    drag: Option<(gpui_kit::Point<Pixels>, bool)>,
    image_focus: FocusHandle,
    /// The accessibility data of a SnapShot is shown in the picture's place.
    data: bool,
    /// A press that began on the empty area: released there too, it closes.
    empty_press: bool,
    pub(super) closed: bool,
    /// The dialog that holds the viewer.
    dialog: Option<DialogId>,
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
            video: None,
            load: Task::ready(()),
            camera: Camera::default(),
            fitted_for: (0., 0.),
            frame: None,
            bounds: Default::default(),
            edit: None,
            attaching: false,
            drag: None,
            image_focus: cx.focus_handle().tab_stop(true),
            data: false,
            empty_press: false,
            closed: false,
            dialog: None,
        };
        viewer.load(window, cx);
        viewer
    });
    let (shown, focus) = (viewer.clone(), viewer.read(cx).focus.clone());
    let title = match viewer.read(cx).video_on_show() {
        true => "Expanded video preview",
        false => "Expanded image preview",
    };
    let id = window.open_dialog(cx, move |dialog, _, _| {
        let (cancel, closed, shown) = (shown.clone(), shown.clone(), shown.clone());
        // The surface has no size: the viewer draws over the window itself. It is the footer,
        // which the surface does not clip, so it needs no layer of its own, and a question
        // opened later lies over it.
        dialog
            .title(title)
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
            .footer(anchored().position(point(px(0.), px(0.))).child(shown))
    });
    viewer.update(cx, |v, _| v.dialog = Some(id));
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
        self.camera = Camera::default();
        self.frame = None;
        self.drag = None;
        self.edit = None;
        self.video = None;
        let read = match self.items.get(self.index).map(|item| &item.content) {
            Some(Content::Picture(read)) => read.clone(),
            Some(Content::Video(copying)) => {
                let copying = copying.clone();
                return self.load_video(copying, window, cx);
            }
            _ => {
                self.load = Task::ready(());
                return;
            }
        };
        self.load = cx.spawn_in(window, async move |this, cx| {
            let loaded = cx.background_spawn(async move { read_loaded(&read) }).await;
            let _ = this.update(cx, |this, cx| {
                this.loaded = Some(loaded);
                cx.notify();
            });
        });
    }

    /// Escape: true closes the viewer.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.edit.is_some() {
            self.step_back(window, cx);
            return false;
        }
        true
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.dialog.take() {
            // The kit calls `on_close` only for its own dismissals.
            self.closed = true;
            window.close_dialog_by_id(id, cx);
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
        if self.edit.is_some() {
            return self.draw_key(event, window, cx);
        }
        let keys = &event.keystroke.modifiers;
        if keys.control || keys.platform || keys.alt {
            return;
        }
        let zoomed = self.camera.zoom > 1.;
        let sideways = (self.frame).is_some_and(|frame| frame.scrolls_sideways(self.camera));
        let zoom = self.camera.zoom;
        match event.keystroke.key.as_str() {
            "left" if zoomed && sideways => self.pan((-40., 0.), cx),
            "right" if zoomed && sideways => self.pan((40., 0.), cx),
            "up" if zoomed => self.pan((0., -40.), cx),
            "down" if zoomed => self.pan((0., 40.), cx),
            "left" if self.items.len() > 1 => self.navigate(-1, window, cx),
            "right" if self.items.len() > 1 => self.navigate(1, window, cx),
            "+" | "=" => self.zoom_to(zoom * 1.5, None, cx),
            "-" => self.zoom_to(zoom / 1.5, None, cx),
            "0" => self.zoom_to(1., None, cx),
            "enter" | "space" if self.image_focus.is_focused(window) => self.toggle_zoom(None, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn pan(&mut self, by: (f32, f32), cx: &mut Context<Self>) {
        if let Some(frame) = self.frame
            && frame.pan(&mut self.camera, by)
        {
            cx.notify();
        }
    }

    /// Zooms around `at`, or around the middle.
    fn zoom_to(&mut self, next: f32, at: Option<gpui_kit::Point<Pixels>>, cx: &mut Context<Self>) {
        // A mark is put where the whole picture is seen.
        if self.edit.is_some() {
            return;
        }
        let from = at.map_or((0., 0.), |at| {
            let from = at - self.bounds.get().center();
            (f32::from(from.x), f32::from(from.y))
        });
        if let Some(frame) = self.frame
            && frame.zoom(&mut self.camera, next, from)
        {
            cx.notify();
        }
    }

    /// A press on the picture: in twice as close, or back to fitted.
    fn toggle_zoom(&mut self, at: Option<gpui_kit::Point<Pixels>>, cx: &mut Context<Self>) {
        let next = if self.camera.zoom > 1. { 1. } else { 2. };
        self.zoom_to(next, at, cx);
    }

    /// The picture, zoomed and scrolled within `room`.
    fn zoomable(
        &mut self,
        natural: (f32, f32),
        frame: Arc<gpui_kit::RenderImage>,
        room: (f32, f32),
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, f32) {
        let fitted = Frame::new(natural, room);
        self.frame = Some(fitted);
        let camera = self.camera;
        let (content, view) = (fitted.content(camera.zoom), fitted.view(camera.zoom));
        let bounds = self.bounds.clone();
        let marks = self.drawing_layer(window, cx);
        let tool = self.edit.as_ref().map(|edit| edit.tool);
        let width = natural.0;
        let name = &self.items[self.index].name;
        let owner = cx.weak_entity();
        let element = div()
            .id("attachment-preview-image")
            .test_support()
            .track_focus(&self.image_focus)
            .relative()
            .w(px(view.0))
            .h(px(view.1))
            .overflow_hidden()
            .rounded_lg()
            .bg(cx.theme().background)
            .focus_visible(|style| style.border_2().border_color(gpui_kit::white()))
            .role(Role::Image)
            .aria_label(SharedString::from(format!("{name}, zoomable image")))
            .aria_description(
                "Click to zoom in or return to fit. Pinch or Ctrl+scroll to zoom, scroll or \
                 drag to pan. Use Enter to toggle zoom, plus or minus to zoom, and 0 to fit.",
            )
            .map(|this| match (camera.zoom > 1., self.drag) {
                _ if tool == Some(edit::Tool::Text) => this.cursor_text(),
                _ if tool == Some(edit::Tool::Erase) => this.cursor_pointer(),
                _ if tool.is_some() => this.cursor_crosshair(),
                (true, Some(_)) => this.cursor_grabbing(),
                (true, None) => this.cursor_grab(),
                (false, _) => this.cursor_pointer(),
            })
            .on_pinch(cx.listener(|this, event: &gpui_kit::PinchEvent, _, cx| {
                let next = this.camera.zoom * (1. + event.delta);
                this.zoom_to(next, Some(event.position), cx);
            }))
            .on_scroll(cx.listener(|this, event: &gpui_kit::ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(16.));
                if event.modifiers.control {
                    // A wheel turned away from the user zooms in.
                    let next = this.camera.zoom * (f32::from(delta.y) * 0.01).exp();
                    this.zoom_to(next, Some(event.position), cx);
                } else {
                    this.pan((-f32::from(delta.x), -f32::from(delta.y)), cx);
                }
                cx.stop_propagation();
            }))
            .on_mouse_down(
                gpui_kit::MouseButton::Left,
                cx.listener(|this, event: &gpui_kit::MouseDownEvent, window, cx| {
                    if this.edit.is_some() {
                        // The keys stay with the viewer, or go to a label's field.
                        window.prevent_default();
                        return this.press_mark(event.position, window, cx);
                    }
                    window.focus(&this.image_focus, cx);
                    this.drag = Some((event.position, false));
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(px(-camera.x))
                    .top(px(-camera.y))
                    .child(
                        img(frame)
                            .w(px(content.0))
                            .h(px(content.1))
                            .when(camera.zoom <= 1., |this| this.rounded_lg()),
                    ),
            )
            .child(
                gpui_kit::canvas(
                    move |area, _, _| bounds.set(area),
                    move |area, _, window, cx| {
                        if let Some(marks) = &marks {
                            Self::paint_drawing(marks, area, width, window, cx);
                        }
                        let (moving, done) = (owner.clone(), owner.clone());
                        window.on_mouse_event(
                            move |event: &gpui_kit::MouseMoveEvent, phase, _, cx| {
                                if phase.bubble() {
                                    let _ = moving.update(cx, |this, cx| this.dragged(event, cx));
                                }
                            },
                        );
                        window.on_mouse_event(
                            move |event: &gpui_kit::MouseUpEvent, phase, _, cx| {
                                if phase.bubble() {
                                    let _ = done.update(cx, |this, cx| this.released(event, cx));
                                }
                            },
                        );
                    },
                )
                .absolute()
                .size_full(),
            )
            .context_menu({
                let owner = cx.weak_entity();
                move |menu, window, cx| {
                    let Some(rows) = owner.upgrade().map(|v| v.read(cx).menu(&owner)) else {
                        return menu;
                    };
                    menus::fill(menu, &rows, window, cx)
                }
            });
        // T3 Code's polite "150% zoom", for a screen reader.
        let note = SharedString::from(format!("{:.0}% zoom", camera.zoom * 100.));
        let element = div()
            .relative()
            .child(element)
            .children(self.label_field(view))
            .child(
                div()
                    .id("media-zoom")
                    .test_support()
                    .size_0()
                    .role(Role::Status)
                    .aria_label(note),
            )
            .into_any_element();
        (element, view.0)
    }

    fn dragged(&mut self, event: &gpui_kit::MouseMoveEvent, cx: &mut Context<Self>) {
        if self.edit.is_some() {
            if event.pressed_button == Some(gpui_kit::MouseButton::Left) {
                return self.drag_mark(event.position, cx);
            }
            return self.lift_mark(cx);
        }
        let Some((from, moved)) = self.drag else {
            return;
        };
        if event.pressed_button != Some(gpui_kit::MouseButton::Left) {
            self.drag = None;
            return cx.notify();
        }
        let by = event.position - from;
        let by = (f32::from(by.x), f32::from(by.y));
        // A press that barely moves is still a press.
        if !moved && by.0.hypot(by.1) <= 4. {
            return;
        }
        self.drag = Some((event.position, true));
        if self.camera.zoom > 1. {
            self.pan((-by.0, -by.1), cx);
        }
    }

    fn released(&mut self, event: &gpui_kit::MouseUpEvent, cx: &mut Context<Self>) {
        if self.edit.is_some() {
            return self.lift_mark(cx);
        }
        if let Some((_, moved)) = self.drag.take() {
            if !moved && event.click_count < 2 {
                self.toggle_zoom(Some(event.position), cx);
            }
            cx.notify();
        }
    }

    fn fail(&self, context: &'static str, error: String, cx: &mut Context<Self>) {
        if let Some(workspace) = &self.workspace {
            let _ = workspace.update(cx, |this, cx| {
                this.fail(context, error);
                cx.notify();
            });
        }
    }

    /// Puts a copy of a sent or received picture into the chat's draft.
    fn add_to_chat(&mut self, cx: &mut Context<Self>) {
        if self.video_on_show() {
            return self.add_video_to_chat(cx);
        }
        let (Some(Ok(loaded)), Some(scope)) = (&self.loaded, &self.scope) else {
            return;
        };
        let name = Some(std::path::Path::new(&*self.items[self.index].name))
            .filter(|name| crate::attachment_preview::image_format(name).is_some())
            .and_then(|name| name.file_name()?.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("image.{}", extension(loaded.format)));
        let (bytes, thread) = (loaded.bytes.clone(), scope.thread.clone());
        let workdir = scope.workdir.clone();
        self.attaching = true;
        let written =
            cx.background_spawn(async move { crate::snapshot::store_private(&name, &bytes) });
        // The result belongs to the chat's draft, so closing the viewer must not drop it.
        let this = cx.entity();
        cx.spawn(async move |_, cx| {
            let written = written.await;
            this.update(cx, |this, cx| {
                this.attaching = false;
                match written {
                    Ok(path) => {
                        if let Some(workspace) = &this.workspace {
                            let _ = workspace.update(cx, |ws, cx| {
                                ws.attach_to_draft(&thread, &[path], &workdir, true, cx)
                            });
                        }
                    }
                    Err(error) => this.fail("Unable to add to chat", error.to_string(), cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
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
        let video = self.video_on_show();
        if item.draft.is_none() && self.scope.is_some() {
            let able = !self.attaching
                && (matches!(self.loaded, Some(Ok(_))) || matches!(self.video, Some(Ok(_))));
            bar = bar.child(
                media_button(
                    "media-add-to-chat",
                    IconName::MessageSquarePlus,
                    "Add to chat",
                    cx,
                )
                .disabled(!able)
                .on_click(cx.listener(|this, _, _, cx| this.add_to_chat(cx))),
            );
        }
        if item.draft.is_some() && !video {
            let able = self.can_draw();
            bar = bar.child(
                media_button("media-draw", IconName::Pencil, "Draw on image", cx)
                    .disabled(!able)
                    .on_click(cx.listener(|this, _, window, cx| this.start_drawing(window, cx))),
            );
        }
        bar.child(
            media_button(
                "close-attachment-preview",
                IconName::X,
                if video {
                    "Close video preview"
                } else {
                    "Close image preview"
                },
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
        if self.video_on_show() {
            return self.video_body(max, cx);
        }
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
                let natural = (loaded.picture.width as f32, loaded.picture.height as f32);
                let frame = loaded.picture.frame.clone();
                self.zoomable(natural, frame, max, window, cx)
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
        if self.fitted_for != (w, h) {
            self.fitted_for = (w, h);
            self.camera = Camera::default();
        }
        let editing = self.edit.is_some();
        let header = if editing {
            self.toolbar(cx)
        } else {
            self.header(cx)
        };
        let (body, width) = self.body(max, window, cx);
        // The drawing tools need more room than a small picture gives.
        let least: f32 = if editing { 520. } else { 224. };
        let failure = self.drawing_failure();
        let dirty = self.unsaved(cx);
        let column = v_flex()
            .id("media-column")
            .occlude()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(width.max(least).min(max.0.max(224.))))
                    .child(header),
            )
            .child(body)
            .children(failure);
        let nav =
            |id: &'static str, icon, label: &'static str, step: isize, cx: &mut Context<Self>| {
                div()
                    .occlude()
                    .child(media_button(id, icon, label, cx).disabled(dirty).on_click(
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
                    if std::mem::take(&mut this.empty_press) && this.edit.is_none() {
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
