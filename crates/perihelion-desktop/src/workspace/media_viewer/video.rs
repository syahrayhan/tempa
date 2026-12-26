//! A video sent or drafted in a chat, in the viewer (T3 Code's
//! `ExpandedImageDialog.tsx`, MIT). The file may only be read through its
//! locator, so the player is given a private copy of it.

use std::path::Path;
use std::sync::atomic::Ordering;

use perihelion_core::SentAttachmentLocator;

use super::*;
use crate::attachment_preview::{PrivateCopy, copy_sent_video};

/// Makes the copy, off the UI thread.
pub(super) type Copying = Arc<dyn Fn() -> PreviewResult<PrivateCopy> + Send + Sync>;

pub(super) struct Video {
    copy: PrivateCopy,
    seconds: Option<u64>,
}

impl Workspace {
    /// The video `locator` means: of the message `item`, or `draft` in the draft.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::workspace) fn open_video(
        &mut self,
        name: String,
        locator: SentAttachmentLocator,
        workdir: PathBuf,
        item: Option<(ItemId, i64)>,
        draft: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let copying: Copying = Arc::new(move || copy_sent_video(&locator, &workdir));
        let mut media = MediaItem::new(name, Content::Video(copying));
        media.draft = draft;
        self.show_media(vec![media], 0, item, window, cx);
    }
}

fn read_video(copying: &Copying) -> Result<Video, SharedString> {
    let copy = copying()?;
    let seconds = crate::preview_view::video_seconds(&copy.path)?;
    Ok(Video { copy, seconds })
}

impl MediaViewer {
    /// The private copy the player would be given.
    #[cfg(test)]
    pub(super) fn video_path(&self) -> Option<PathBuf> {
        match &self.video {
            Some(Ok(video)) => Some(video.copy.path.clone()),
            _ => None,
        }
    }

    pub(super) fn video_on_show(&self) -> bool {
        matches!(
            self.items.get(self.index),
            Some(MediaItem {
                content: Content::Video(_),
                ..
            })
        )
    }

    pub(super) fn load_video(
        &mut self,
        copying: Copying,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load = cx.spawn_in(window, async move |this, cx| {
            let video = cx
                .background_spawn(async move { read_video(&copying) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.video = Some(video);
                cx.notify();
            });
        });
    }

    fn play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(video)) = &self.video else { return };
        if let Err(error) = crate::preview_view::play_video(&video.copy.path, window) {
            self.fail("Couldn't play the video", error, cx);
        }
    }

    /// The draft is given the copy itself, which then stays.
    pub(super) fn add_video_to_chat(&mut self, cx: &mut Context<Self>) {
        let (Some(Ok(video)), Some(scope), Some(workspace)) =
            (&self.video, &self.scope, self.workspace.clone())
        else {
            return;
        };
        video.copy.keep.store(true, Ordering::Relaxed);
        let (path, thread) = (video.copy.path.clone(), scope.thread.clone());
        let workdir = scope.workdir.clone();
        // The workspace looks at the viewer while it takes the file.
        cx.defer(move |cx| {
            let _ = workspace.update(cx, |ws, cx| {
                ws.attach_to_draft(&thread, &[path], &workdir, true, cx);
                cx.notify();
            });
        });
    }

    pub(super) fn video_body(&self, max: (f32, f32), cx: &mut Context<Self>) -> (AnyElement, f32) {
        let width = max.0.min(512.);
        let card = |id: &'static str| {
            v_flex()
                .id(id)
                .test_support()
                .h(px(192.))
                .w(px(width))
                .items_center()
                .justify_center()
                .gap_3()
                .p_6()
                .rounded_lg()
                .border_1()
                .border_color(gpui_kit::white().opacity(0.2))
                .bg(gpui_kit::black())
                .text_sm()
                .text_color(gpui_kit::white())
        };
        let card = match &self.video {
            None => card("attachment-preview-loading").child("Loading local preview…"),
            Some(Err(error)) => card("attachment-preview-error").child(error.clone()),
            Some(Ok(video)) => {
                let file = Path::new(&video.copy.path);
                let kind = (file.extension()).map(|e| e.to_string_lossy().to_uppercase());
                let parts = [
                    Some(
                        format!("{} video", kind.unwrap_or_default())
                            .trim()
                            .to_owned(),
                    ),
                    video.seconds.map(|s| format!("{}:{:02}", s / 60, s % 60)),
                ];
                card("media-video")
                    .child(parts.into_iter().flatten().collect::<Vec<_>>().join(" · "))
                    .child(
                        // White on the black card, whatever the theme. The kit
                        // paints a custom colour as a tint.
                        Button::new("media-play-video")
                            .custom(
                                ButtonCustomVariant::new(cx)
                                    .color(gpui_kit::white())
                                    .foreground(gpui_kit::white())
                                    .hover_foreground(gpui_kit::white())
                                    .hover(gpui_kit::white().opacity(0.3))
                                    .active(gpui_kit::white().opacity(0.4)),
                            )
                            .icon(IconName::Play)
                            .label("Play video")
                            .on_click(cx.listener(|this, _, window, cx| this.play(window, cx))),
                    )
            }
        };
        (card.into_any_element(), width)
    }
}
