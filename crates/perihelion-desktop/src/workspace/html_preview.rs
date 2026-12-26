//! `html_preview`: a page drawn out of sight for the agent to look at before it
//! publishes it, one at a time, in the same web view as the chat's visuals.

use std::collections::VecDeque;

use super::*;
use gpui_kit::Task;
use perihelion_engine::{BridgeCall, BridgeReply, HtmlPreview, preview_document};

#[derive(Default)]
pub(super) struct Previews {
    waiting: VecDeque<BridgeCall>,
    drawing: Option<Task<()>>,
}

impl Workspace {
    pub(super) fn on_html_preview(
        &mut self,
        call: BridgeCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.visuals.previews.waiting.push_back(call);
        self.next_preview(window, cx);
    }

    fn next_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.visuals.previews.drawing.is_some() {
            return;
        }
        let Some(call) = self.visuals.previews.waiting.pop_front() else {
            return;
        };
        // Read now: the page may ask for the mode that is not on screen.
        let now = cx.theme().is_dark();
        let css = [false, true].map(|dark| visuals::root_css(dark, cx));
        let engine = self.engine.clone();
        self.visuals.previews.drawing = Some(cx.spawn_in(window, async move |this, cx| {
            let reply = if call.stop_flag().load(std::sync::atomic::Ordering::SeqCst) {
                Err("The turn was stopped.".to_owned())
            } else {
                let (chat, args) = (call.chat.clone(), call.args.clone());
                let prepared = cx
                    .background_spawn(async move { engine.html_preview_page(&chat, &args) })
                    .await;
                match prepared {
                    Ok(preview) => {
                        let dark = preview.dark.unwrap_or(now);
                        draw(preview, &css[usize::from(dark)], dark, cx).await
                    }
                    Err(error) => Err(error),
                }
            };
            call.answer(reply);
            let _ = this.update_in(cx, |this, window, cx| {
                this.visuals.previews.drawing = None;
                this.next_preview(window, cx);
            });
        }));
    }
}

#[cfg(not(target_os = "macos"))]
async fn draw(
    preview: HtmlPreview,
    css: &str,
    _: bool,
    _: &mut gpui_kit::AsyncWindowContext,
) -> BridgeReply {
    let _ = preview_document(&preview.page, css);
    Err("Previews are drawn on macOS only for now.".into())
}

#[cfg(target_os = "macos")]
async fn draw(
    preview: HtmlPreview,
    css: &str,
    dark: bool,
    cx: &mut gpui_kit::AsyncWindowContext,
) -> BridgeReply {
    use crate::browser_view::visual_page::{self, VisualMessage};
    use perihelion_engine::PageEvent;
    use visuals::native::{CRASHED, FAILED, LATE, LIMIT, SETTLE, load, out_of_sight, timeout};

    /// Console lines told; the rest are only counted.
    const LINES: usize = 20;
    /// The tallest picture, as T3 Code's.
    const TALLEST: u32 = 4_000;

    let width = preview.width;
    let document = preview_document(&preview.page, css);
    let (messages, heard) = async_channel::bounded(256);
    let (page, _held) = load(document, width, dark, messages, cx)?;
    let started = std::time::Instant::now();
    let (mut lines, mut omitted) = (Vec::new(), 0usize);
    let mut note = |event: PageEvent| {
        if let PageEvent::Console { level, text } = event {
            if lines.len() < LINES {
                lines.push(serde_json::json!({"level": level, "text": text}));
            } else {
                omitted += 1;
            }
        }
    };
    let content = loop {
        match timeout(LIMIT, heard.recv(), cx).await {
            Some(Ok(VisualMessage::Page(PageEvent::Ready(height)))) => break height,
            Some(Ok(VisualMessage::Page(event))) => note(event),
            Some(Ok(VisualMessage::Crashed) | Err(_)) | None => return Err(CRASHED.into()),
        }
        if started.elapsed() >= LIMIT {
            return Err(LATE.into());
        }
    };
    let captured = content.clamp(1, TALLEST);
    let _ = page.set_bounds(out_of_sight(width, captured));
    cx.background_executor().timer(SETTLE).await;
    let shot = visual_page::snapshot(&page, f64::from(width));
    let shot = timeout(LIMIT, shot.recv(), cx)
        .await
        .ok_or(LATE)?
        .ok()
        .flatten()
        .ok_or(FAILED)?;
    while let Ok(VisualMessage::Page(event)) = heard.try_recv() {
        note(event);
    }
    if omitted > 0 {
        let text = format!("{omitted} more console messages were omitted.");
        lines.push(serde_json::json!({"level": "warning", "text": text}));
    }
    let data = cx
        .background_spawn(async move {
            // All of it, or only the unsendable field inside would move.
            let shot = shot;
            let tiff = shot.0.TIFFRepresentation()?.to_vec();
            png_of(&tiff, width, captured)
        })
        .await
        .ok_or(FAILED)?;
    let mut said = serde_json::json!({
        "width": width,
        "contentHeight": content,
        "capturedHeight": captured,
        "consoleMessages": lines,
        "screenshot": {"mimeType": "image/png", "width": width, "height": captured},
    });
    if !preview.missing.is_empty() {
        said["missingImages"] = serde_json::json!(preview.missing);
    }
    Ok(vec![
        serde_json::json!({"type": "image", "data": data, "mimeType": "image/png"}),
        serde_json::json!({"type": "text", "text": said.to_string()}),
    ])
}

/// The picture as base64 PNG, one pixel to a CSS pixel.
#[cfg(target_os = "macos")]
fn png_of(tiff: &[u8], width: u32, height: u32) -> Option<String> {
    use base64::Engine as _;
    let mut shot = image::load_from_memory_with_format(tiff, image::ImageFormat::Tiff).ok()?;
    if (shot.width(), shot.height()) != (width, height) {
        shot = shot.resize_exact(width, height, image::imageops::FilterType::Triangle);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    shot.to_rgb8()
        .write_to(&mut out, image::ImageFormat::Png)
        .ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(out.into_inner()))
}
