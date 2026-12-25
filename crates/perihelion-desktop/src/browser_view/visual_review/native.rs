//! Native WKWebView snapshot and its Browser dock controls.

use super::{
    Finished, MAX_IMAGE_BYTES, NO_IMAGE, Review, Shot, Snapshot, Source, TOO_LARGE, Viewport,
    valid_pixels,
};
use crate::{
    browser_view::{BrowserView, Phase, PreviewScope, element_context::ElementPick},
    motion::Button,
};
use block2::RcBlock;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, Role, StatefulInteractiveElement as _, Styled as _, StyledImage as _, Task,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
        button::ButtonVariants as _, h_flex, v_flex,
    },
    div, img,
};
use objc2::{MainThreadMarker, rc::Weak};
use objc2_app_kit::NSImage;
use objc2_foundation::{NSError, NSPoint, NSRect, NSSize};
use objc2_web_kit::WKSnapshotConfiguration;
use std::time::Duration;
use wry::WebViewExtMacOS as _;

const PAGE_UNAVAILABLE: &str = "Open this worktree's local preview and wait for it to load.";
const INTERRUPTED: &str = "The preview changed before capture completed. Try again.";
const TIMED_OUT: &str = "The preview didn't respond in time. Try capturing again.";

fn viewport(page: &wry::WebView) -> Option<Viewport> {
    MainThreadMarker::new()?;
    let webview = page.webview();
    let size = webview.bounds().size;
    let scale = webview.window()?.backingScaleFactor();
    // Only reading from the main-thread WKWebView; no JavaScript is required.
    let (zoom, magnification) = unsafe { (webview.pageZoom(), webview.magnification()) };
    let metrics = Viewport {
        width: size.width,
        height: size.height,
        scale,
        zoom,
        magnification,
    };
    (!webview.isHiddenOrHasHiddenAncestor()).then_some(metrics)
}

/// Snapshots the visible page, or only `area` (`[x, y, width, height]` in
/// CSS pixels), as TIFF, if it is still showing `route`.
pub(in crate::browser_view) fn capture(
    page: &wry::WebView,
    route: url::Url,
    area: Option<[f64; 4]>,
    reply: async_channel::Sender<Result<Vec<u8>, &'static str>>,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        let _ = reply.try_send(Err(NO_IMAGE));
        return;
    };
    let webview = page.webview();
    // The default rect/width capture the entire *visible viewport* at native scale.
    let config = unsafe { WKSnapshotConfiguration::new(mtm) };
    if let Some([x, y, width, height]) = area {
        // The snapshot rect is in view points; page zoom scales CSS pixels.
        unsafe {
            let zoom = webview.pageZoom();
            config.setRect(NSRect::new(
                NSPoint::new(x * zoom, y * zoom),
                NSSize::new(width * zoom, height * zoom),
            ));
        }
    }
    let observed = Weak::from_retained(&webview);
    let completion = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
        if reply.is_closed() {
            return;
        }
        if MainThreadMarker::new().is_none() {
            let _ = reply.try_send(Err(NO_IMAGE));
            return;
        }
        // A redirect or same-document route change may have happened before
        // the app received its navigation event. Reject before copying pixels.
        let current = observed.load().and_then(|webview| unsafe {
            if webview.isLoading() || webview.isHiddenOrHasHiddenAncestor() {
                return None;
            }
            url::Url::parse(&webview.URL()?.absoluteString()?.to_string()).ok()
        });
        if current.as_ref() != Some(&route) {
            let _ = reply.try_send(Err(INTERRUPTED));
            return;
        }
        let tiff = if error.is_null() {
            // WebKit owns the image until the block returns. Copy only the
            // resulting plain bytes across to the background executor.
            unsafe { image.as_ref() }
                .and_then(NSImage::TIFFRepresentation)
                .ok_or(NO_IMAGE)
                .and_then(|data| {
                    if data.length() > MAX_IMAGE_BYTES {
                        Err(TOO_LARGE)
                    } else {
                        Ok(data.to_vec())
                    }
                })
        } else {
            Err(NO_IMAGE)
        };
        let _ = reply.try_send(tiff);
    });
    // WebKit calls this copied, typed completion once. It captures only a
    // bounded sender and a weak reference to check the document it captured.
    unsafe {
        webview.takeSnapshotWithConfiguration_completionHandler(Some(&config), &completion);
    }
}

impl BrowserView {
    pub(crate) fn set_preview_scope(
        &mut self,
        scope: Option<PreviewScope>,
        cx: &mut Context<Self>,
    ) {
        if scope != self.preview_scope {
            let previous = self.preview_scope.as_ref();
            let reload = scope.as_ref().is_some_and(|next| {
                previous.map(|prev| (&prev.project, &prev.worktree))
                    != Some((&next.project, &next.worktree))
                    && self
                        .url
                        .as_deref()
                        .and_then(crate::browser_view::element_context::origin)
                        .as_ref()
                        == Some(&next.origin)
            });
            self.reset_element_pick(cx);
            self.clear_visual_review(cx);
            self.preview_scope = scope;
            if reload {
                // When two worktrees share a port, do not capture the old
                // document as if it belonged to the newly selected worktree.
                self.reload(cx);
            }
            cx.notify();
        }
    }

    pub(in crate::browser_view) fn pause_visual_review(&mut self) {
        self.capture_task = Task::ready(());
        self.visual_review.pause();
    }

    fn clear_visual_review(&mut self, cx: &mut Context<Self>) {
        self.capture_task = Task::ready(());
        self.visual_review.clear();
        self.sync_native(cx);
        cx.notify();
    }

    fn visual_source(&self, cx: &App) -> Result<Source, &'static str> {
        let route = self.eligible_element_page(cx).ok_or(PAGE_UNAVAILABLE)?;
        let native = self.page.as_ref().ok_or(NO_IMAGE)?.read(cx);
        let viewport = viewport(native.raw()).ok_or(NO_IMAGE)?;
        let (width, height) = (
            (viewport.width * viewport.scale).ceil() as u32,
            (viewport.height * viewport.scale).ceil() as u32,
        );
        if !valid_pixels((width, height)) {
            return Err(TOO_LARGE);
        }
        Ok(Source { route, viewport })
    }

    fn capture_visual(&mut self, shot: Shot, cx: &mut Context<Self>) {
        // Button state is guidance only; re-check the actual native page and
        // scope within the click handler and again on completion.
        if self.visual_review.pending.is_some()
            || self.visual_review.comparing
            || matches!(self.element_pick, ElementPick::Waiting { .. })
        {
            return;
        }
        let started = (|| {
            let source = self.visual_source(cx)?;
            let id = self.visual_review.begin(shot, source.clone())?;
            Ok((source, id))
        })();
        let (source, id) = match started {
            Ok(started) => started,
            Err(reason) => {
                self.visual_review.notice = Some(reason);
                cx.notify();
                return;
            }
        };
        let Some(page) = &self.page else { return };
        let (reply, data) = async_channel::bounded(1);
        capture(page.read(cx).raw(), source.route.clone(), None, reply);
        let before = match shot {
            Shot::Before => None,
            Shot::After => self.visual_review.before.clone(),
        };
        self.capture_task = cx.spawn(async move |this, cx| {
            let timeout = cx.background_executor().timer(Duration::from_secs(10));
            let bytes = futures_lite::future::race(
                async { data.recv().await.unwrap_or(Err(NO_IMAGE)) },
                async {
                    timeout.await;
                    Err(TIMED_OUT)
                },
            )
            .await;
            let result = match bytes {
                Ok(bytes) => {
                    cx.background_spawn(async move {
                        let snapshot = Snapshot::decode(source, &bytes)?;
                        let changed = before
                            .as_ref()
                            .map(|before| snapshot.changes_from(before))
                            .transpose()?;
                        Ok(Finished { snapshot, changed })
                    })
                    .await
                }
                Err(reason) => Err(reason),
            };
            let _ = this.update(cx, |this, cx| {
                let current = this.visual_source(cx).map_err(|_| INTERRUPTED);
                this.visual_review.finish(id, current, result);
                if this.visual_review.comparing {
                    this.reset_element_pick(cx);
                }
                this.sync_native(cx);
                cx.notify();
            });
        });
        cx.notify();
    }

    pub(in crate::browser_view) fn render_visual_review_controls(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.preview_scope.as_ref()?;
        let Review {
            before,
            after,
            pending,
            comparing,
            notice,
            ..
        } = &self.visual_review;
        let current = self.eligible_element_page(cx);
        let eligible =
            current.is_some() && !matches!(self.element_pick, ElementPick::Waiting { .. });
        let pair_ready = after
            .as_ref()
            .is_some_and(|(shot, _)| current.as_ref() == Some(&shot.source.route));
        let status = if let Some(pending) = pending {
            match pending.shot {
                Shot::Before => "Capturing Before…",
                Shot::After => "Capturing After…",
            }
        } else if let Some(notice) = notice {
            notice
        } else if *comparing {
            "Preview captures are kept only in this session."
        } else if !eligible {
            PAGE_UNAVAILABLE
        } else if before.is_some() {
            "Before captured. Make your changes, then capture After."
        } else {
            "Capture this local viewport before and after a change."
        };
        let live_buttons = || {
            h_flex()
                .gap_1()
                .child(
                    Button::new("browser-visual-before")
                        .outline()
                        .xsmall()
                        .label("Capture Before")
                        .disabled(!eligible || pending.is_some())
                        .on_click(
                            cx.listener(|this, _, _, cx| this.capture_visual(Shot::Before, cx)),
                        ),
                )
                .child(
                    Button::new("browser-visual-after")
                        .outline()
                        .xsmall()
                        .label("Capture After")
                        .disabled(!eligible || pending.is_some() || before.is_none())
                        .on_click(
                            cx.listener(|this, _, _, cx| this.capture_visual(Shot::After, cx)),
                        ),
                )
                .child(
                    Button::new("browser-visual-show")
                        .ghost()
                        .xsmall()
                        .label("Compare")
                        .disabled(!pair_ready || pending.is_some())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some((after, _)) = &this.visual_review.after
                                && this.eligible_element_page(cx).as_ref()
                                    == Some(&after.source.route)
                            {
                                this.visual_review.comparing = true;
                                this.visual_review.notice = None;
                                this.reset_element_pick(cx);
                                this.sync_native(cx);
                                cx.notify();
                            }
                        })),
                )
        };
        let buttons = if *comparing {
            h_flex().gap_1().child(
                Button::new("browser-visual-live")
                    .outline()
                    .xsmall()
                    .label("Back to live preview")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.visual_review.comparing = false;
                        this.sync_native(cx);
                        cx.notify();
                    })),
            )
        } else {
            live_buttons()
        };
        Some(
            v_flex()
                .min_w_0()
                .flex_shrink_0()
                .gap_1()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(div().text_xs().font_semibold().child("Visual review"))
                .child(
                    div()
                        .id("browser-visual-status")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(status)
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .child(status),
                )
                .child(
                    buttons.flex_wrap().child(
                        Button::new("browser-visual-clear")
                            .ghost()
                            .xsmall()
                            .label("Clear")
                            .accessibility_label("Clear visual review")
                            .disabled(before.is_none() && pending.is_none())
                            .on_click(cx.listener(|this, _, _, cx| this.clear_visual_review(cx))),
                    ),
                )
                .into_any_element(),
        )
    }

    pub(in crate::browser_view) fn render_visual_comparison(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = &self.visual_review;
        if !state.comparing || self.phase != Phase::Showing {
            return None;
        }
        let before = state.before.as_ref()?;
        let (after, changed) = state.after.as_ref()?;
        let (width, height) = after.pixels;
        let percentage = *changed as f64 * 100. / f64::from(width * height);
        let summary = if *changed == 0 {
            format!("No pixels changed · {width} × {height} px")
        } else {
            format!("{changed} pixels changed ({percentage:.2}%) · {width} × {height} px")
        };
        let card = |label, shot: &Snapshot| {
            v_flex()
                .gap_2()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(div().text_xs().font_semibold().child(label))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .border_1()
                        .border_color(cx.theme().border)
                        .overflow_hidden()
                        .child(
                            img(shot.image.clone())
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        ),
                )
        };
        Some(
            v_flex()
                .size_full()
                .min_h_0()
                .gap_3()
                .p_3()
                .child(
                    div()
                        .id("browser-visual-summary")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(summary.clone())
                        .text_sm()
                        .child(summary),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_h_0()
                        .items_stretch()
                        .gap_2()
                        .child(card("Before", before))
                        .child(card("After", after)),
                )
                .into_any_element(),
        )
    }
}
