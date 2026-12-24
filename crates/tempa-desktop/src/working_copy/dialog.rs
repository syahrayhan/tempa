//! The list of kept texts, which also reaches those whose file or worktree is gone.

use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, px,
};

use super::recovery::{self, Entry, Recovery};
use crate::motion::Button;

/// The button a notice about kept text carries.
pub(crate) fn notice_button(notice: &str, cx: &App) -> Option<Button> {
    let about = cx.try_global::<Recovery>()?.notice.as_ref()?;
    notice.ends_with(about.as_ref()).then(|| {
        Button::new("notice-recovered")
            .outline()
            .xsmall()
            .label("Recovered edits")
            .on_click(|_, window, cx| open(window, cx))
    })
}

fn open(window: &mut Window, cx: &mut App) {
    let list = cx.new(RecoveredEdits::new);
    window.open_dialog(cx, move |frame, window, _| {
        frame
            .title("Recovered edits")
            .w((window.viewport_size().width - px(42.)).min(px(560.)))
            .child(list.clone())
    });
}

struct RecoveredEdits {
    /// `None` until the folder is read.
    entries: Option<Vec<Entry>>,
}

impl RecoveredEdits {
    fn new(cx: &mut Context<Self>) -> Self {
        let dir = recovery::dir(cx);
        cx.spawn(async move |this, cx| {
            let entries = cx
                .background_spawn(async move { dir.map(|dir| recovery::list(&dir)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.entries = Some(entries.unwrap_or_default());
                cx.notify();
            });
        })
        .detach();
        Self { entries: None }
    }

    fn copy(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.as_ref().and_then(|entries| entries.get(ix)) else {
            return;
        };
        let file = entry.file.clone();
        cx.spawn(async move |_, cx| {
            let text = cx
                .background_spawn(async move { recovery::text(&file) })
                .await;
            if let Some(text) = text {
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
            }
        })
        .detach();
    }

    fn delete(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(entries) = &mut self.entries
            && ix < entries.len()
        {
            recovery::remove(Some(&entries.remove(ix).file));
            cx.notify();
        }
    }
}

impl Render for RecoveredEdits {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let now = tempa_core::now_ms().max(0) as u64;
        let list = v_flex()
            .id("recovered-edits")
            .max_h(px(360.))
            .overflow_y_scroll()
            .gap_2()
            .text_xs();
        let Some(entries) = &self.entries else {
            return list.child(div().text_color(muted).child("Reading\u{2026}"));
        };
        if entries.is_empty() {
            return list.child(div().text_color(muted).child("Nothing is kept."));
        }
        list.children(entries.iter().enumerate().map(|(ix, entry)| {
            let path = entry.path.display().to_string();
            h_flex()
                .gap_2()
                .child(div().flex_1().min_w_0().child(path.clone()))
                .child(
                    div()
                        .flex_none()
                        .text_color(muted)
                        .child(crate::review_view::relative_age(now, entry.kept_ms)),
                )
                .child(
                    Button::new(SharedString::from(format!("recovered-copy-{ix}")))
                        .outline()
                        .xsmall()
                        .label("Copy")
                        .accessibility_label(format!("Copy the text kept for {path}"))
                        .on_click(cx.listener(move |this, _, _, cx| this.copy(ix, cx))),
                )
                .child(
                    Button::new(SharedString::from(format!("recovered-delete-{ix}")))
                        .outline()
                        .xsmall()
                        .label("Delete")
                        .accessibility_label(format!("Delete the text kept for {path}"))
                        .on_click(cx.listener(move |this, _, _, cx| this.delete(ix, cx))),
                )
        }))
    }
}
