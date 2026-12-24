//! "Annotate preview": the user drags a box over the local preview, and a
//! picture of it goes to the composer. Limited to the same loopback preview as
//! the element picker.

#[cfg(target_os = "macos")]
use std::{io::Cursor, time::Duration};

#[cfg(target_os = "macos")]
use gpui_kit::{
    AppContext as _, Context, Task,
    assets::IconName,
    component::{Disableable as _, Sizable as _, button::ButtonVariants as _},
};

#[cfg(target_os = "macos")]
use crate::motion::Button;

#[cfg(target_os = "macos")]
use super::{BrowserEvent, BrowserView, PageMessage, element_context::origin, native_js};

#[cfg(target_os = "macos")]
const SCRIPT: &str = include_str!("annotate.js");

/// Smallest side of a box, in CSS pixels, as in the page script.
const MIN_SIDE: f64 = 3.;

/// The picture could not be taken or read back.
#[cfg(target_os = "macos")]
const CAPTURE_FAILED: &str = "Couldn't capture that region. Try again.";

/// A box the user is drawing on `page`.
#[cfg(target_os = "macos")]
pub(super) struct Annotating {
    request: u64,
    pub(super) page: url::Url,
}

/// The `[x, y, width, height]` the page script returned, if it is a real box.
fn region(json: &str) -> Option<[f64; 4]> {
    let [x, y, width, height]: [f64; 4] = serde_json::from_str(json).ok()?;
    let sane = |value: f64| (0. ..=100_000.).contains(&value);
    ([x, y, width, height].into_iter().all(sane) && width >= MIN_SIDE && height >= MIN_SIDE)
        .then_some([x, y, width, height])
}

/// What the composer says about the picture. The query and fragment are left
/// out: they are where tokens end up.
fn describe(page: &url::Url, [x, y, width, height]: [f64; 4]) -> String {
    let address: String = format!("{}{}", page.origin().ascii_serialization(), page.path())
        .chars()
        .take(200)
        .collect();
    format!(
        "Annotated region of the local preview at `{address}`: \
         {width:.0}×{height:.0} CSS px at ({x:.0}, {y:.0}). The screenshot is attached."
    )
}

#[cfg(target_os = "macos")]
fn png(tiff: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory_with_format(tiff, image::ImageFormat::Tiff).ok()?;
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

#[cfg(target_os = "macos")]
impl BrowserView {
    pub(super) fn reset_annotation(&mut self, cx: &mut Context<Self>) {
        self.annotation_task = Task::ready(());
        if let Some(annotating) = self.annotating.take()
            && let (Some(native), Some(origin)) = (&self.page, origin(annotating.page.as_str()))
        {
            native_js::call(
                native.read(cx).raw(),
                SCRIPT,
                &[
                    ("origin", &origin),
                    ("request", &annotating.request.to_string()),
                    ("operation", "cancel"),
                ],
                |_| {},
            );
        }
    }

    /// The toolbar's "Annotate preview", usable while the local preview is up.
    pub(super) fn annotate_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        let active = self.annotating.is_some();
        let usable =
            active || (!self.visual_review.comparing && self.eligible_element_page(cx).is_some());
        Some(
            Button::new("browser-annotate")
                .ghost()
                .xsmall()
                .icon(IconName::MousePointerClick)
                .toggled(active)
                .accessibility_label(if active {
                    "Cancel annotation"
                } else {
                    "Annotate preview"
                })
                .tooltip(if active {
                    "Cancel annotation (Esc)"
                } else {
                    "Annotate a region of this worktree's app"
                })
                .disabled(!usable)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_annotation(cx))),
        )
    }

    /// Starts drawing a box, or cancels the one being drawn.
    pub(super) fn toggle_annotation(&mut self, cx: &mut Context<Self>) {
        let cancel = self.annotating.is_some();
        // Also ends an element pick: the page takes one of the two at a time.
        self.reset_element_pick(cx);
        cx.notify();
        if cancel {
            return;
        }
        let Some(page) = self.eligible_element_page(cx) else {
            return;
        };
        let Some(scope) = &self.preview_scope else {
            return;
        };
        self.element_request = self.element_request.wrapping_add(1);
        let request = self.element_request;
        let messages = self.messages.clone();
        let Some(native) = &self.page else { return };
        let native = native.read(cx).raw();
        if native_js::call(
            native,
            SCRIPT,
            &[
                ("origin", &scope.origin),
                ("request", &request.to_string()),
                ("operation", "pick"),
            ],
            move |json| {
                let _ = messages.try_send(PageMessage::RegionPicked { request, json });
            },
        ) {
            let _ = native.focus();
            self.annotating = Some(Annotating { request, page });
        }
    }

    /// Photographs the box the page reported and hands it to the workspace.
    pub(super) fn region_picked(
        &mut self,
        request: u64,
        json: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.annotating.as_ref().map(|a| a.request) != Some(request) {
            return;
        }
        let Some(Annotating { page, .. }) = self.annotating.take() else {
            return;
        };
        cx.notify();
        let Some(area) = json.as_deref().and_then(region) else {
            return;
        };
        if self.eligible_element_page(cx).as_ref() != Some(&page) {
            return;
        }
        let (Some(native), Some(scope)) = (&self.page, self.preview_scope.clone()) else {
            return;
        };
        let (reply, data) = async_channel::bounded(1);
        let raw = native.read(cx).raw();
        super::visual_review::capture(raw, page.clone(), Some(area), reply);
        let text = describe(&page, area);
        self.annotation_task = cx.spawn(async move |this, cx| {
            let timeout = cx.background_executor().timer(Duration::from_secs(10));
            let tiff = futures_lite::future::race(
                async { data.recv().await.ok().and_then(Result::ok) },
                async {
                    timeout.await;
                    None
                },
            )
            .await;
            let png = match tiff {
                Some(tiff) => cx.background_spawn(async move { png(&tiff) }).await,
                None => None,
            };
            let _ = this.update(cx, |_, cx| match png {
                Some(png) => cx.emit(BrowserEvent::Annotation {
                    thread: scope.thread,
                    origin: scope.origin,
                    png,
                    text,
                }),
                None => cx.emit(BrowserEvent::SendToChat(CAPTURE_FAILED.into())),
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn a_snapshot_becomes_a_png() {
        let mut tiff = Vec::new();
        image::DynamicImage::new_rgba8(3, 2)
            .write_to(&mut Cursor::new(&mut tiff), image::ImageFormat::Tiff)
            .unwrap();
        assert_eq!(&png(&tiff).unwrap()[..4], b"\x89PNG");
        assert!(png(b"not an image").is_none());
    }

    #[test]
    fn only_a_real_box_is_taken_and_the_note_drops_the_query() {
        assert_eq!(region("[10,20.5,30,40]"), Some([10., 20.5, 30., 40.]));
        for bad in [
            "[0,0,2,40]",
            "[-1,0,30,40]",
            "[0,0,30]",
            "[0,0,1e9,40]",
            "{}",
            "null",
        ] {
            assert_eq!(region(bad), None, "{bad}");
        }
        let page = url::Url::parse("http://localhost:3000/a%60b/c?token=secret#frag").unwrap();
        assert_eq!(
            describe(&page, [1.4, 2.6, 30., 40.]),
            "Annotated region of the local preview at `http://localhost:3000/a%60b/c`: \
             30×40 CSS px at (1, 3). The screenshot is attached."
        );
    }
}
