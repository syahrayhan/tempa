//! Native inline previews backed by the original assistant item. No image
//! reference is inferred from Markdown, file attachments or tool output.
use super::*;
use gpui_kit::{ObjectFit, RenderImage, StyledImage as _, Task, base::TestSupportExt as _};
use perihelion_core::assistant_image::{OwnedAssistantImage, is_preview_item};
use std::sync::Arc;

enum ImageState {
    Loading,
    Ready(Arc<RenderImage>),
    Unavailable,
}

struct ImageView {
    item_id: ItemId,
    workspace: WeakEntity<Workspace>,
    state: ImageState,
    outer_width: Pixels,
    outer_height: Pixels,
    _load: Task<()>,
}

impl ImageView {
    fn new(
        engine: Engine,
        workspace: WeakEntity<Workspace>,
        owner: OwnedAssistantImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let size = owner.dimensions.expect("owned preview has dimensions");
        let item_id = owner.item_id.clone();
        let (w, h) = (size.width as f32, size.height as f32);
        let scale = (420. / w).min(296. / h).min(1.);
        let outer_width = px((w * scale).max(140.));
        let outer_height = px((h * scale).max(72.));
        cx.on_release_in(window, |image, window, _| {
            if let ImageState::Ready(frame) = &image.state {
                let _ = window.drop_image(frame.clone());
            }
        })
        .detach();
        let load = cx.spawn(async move |this, cx| {
            let picture = cx
                .background_spawn(async move {
                    let mut pixels = engine.store().assistant_image(&owner).ok()??;
                    if pixels.len() != size.byte_len()? {
                        return None;
                    }
                    for pixel in pixels.as_chunks_mut::<4>().0 {
                        pixel.swap(0, 2); // GPUI RenderImage uses BGRA.
                    }
                    let buffer = image::RgbaImage::from_raw(size.width, size.height, pixels)?;
                    Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.state = picture.map_or(ImageState::Unavailable, ImageState::Ready);
                cx.notify();
            });
        });
        Self {
            item_id,
            workspace,
            state: ImageState::Loading,
            outer_width,
            outer_height,
            _load: load,
        }
    }
}

impl Render for ImageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.state {
            ImageState::Ready(frame) => {
                let (workspace, item) = (self.workspace.clone(), self.item_id.clone());
                div()
                    .id(image_id("assistant-native-image", &self.item_id))
                    .test_support()
                    .size_full()
                    .cursor_pointer()
                    .role(gpui_kit::Role::Button)
                    .aria_label("Preview assistant image")
                    .on_click(move |_, window, cx| {
                        let _ = workspace
                            .update(cx, |this, cx| this.open_reply_picture(&item, window, cx));
                    })
                    .child(
                        img(frame.clone())
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .into_any_element()
            }
            ImageState::Loading => div()
                .id(image_id("assistant-image-loading", &self.item_id))
                .test_support()
                .child("Loading local image…")
                .into_any_element(),
            ImageState::Unavailable => unavailable(&self.item_id).into_any_element(),
        };
        v_flex()
            .gap_1()
            .w_full()
            .max_w(self.outer_width)
            .min_w_0()
            .text_xs()
            .text_color(theme::palette(cx).text_secondary)
            .child(div().child("Assistant image"))
            .child(
                div()
                    .h(self.outer_height)
                    .rounded(cx.theme().radius)
                    .bg(theme::palette(cx).inset)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(content),
            )
    }
}

fn image_id(prefix: &str, item: &ItemId) -> SharedString {
    format!("{prefix}-{item}").into()
}

fn unavailable(item: &ItemId) -> impl IntoElement {
    div()
        .id(image_id("assistant-image-unavailable", item))
        .test_support()
        .text_xs()
        .child("Image preview unavailable")
}

impl Workspace {
    pub(super) fn render_assistant_image(
        &self,
        item: &Item,
        open: &OpenThread,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !is_preview_item(item) {
            return None;
        }
        let Some(owner) = OwnedAssistantImage::from_item(item, &open.thread.id)
            .filter(|image| image.dimensions.is_some())
        else {
            // Invalid chunks and forks have a marker, but no usable pixels.
            return Some(unavailable(&item.id).into_any_element());
        };
        let key = SharedString::from(format!("assistant-image-{}", owner.item_id));
        let engine = self.engine.clone();
        let workspace = cx.weak_entity();
        let entity = window.use_keyed_state(key, cx, move |window, cx| {
            ImageView::new(engine, workspace, owner, window, cx)
        });
        Some(entity.into_any_element())
    }
}
