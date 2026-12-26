//! The card of a captured picture, in the composer and in a sent message
//! (T3 Code's `SnapShotAttachmentDetails.tsx`, MIT).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{
    Asset, ClipboardItem, Div, Image, ImageFormat, ImageSource, ObjectFit, RenderImage,
    StyledImage as _, WeakEntity, base::TestSupportExt as _, base::text::TextViewState,
    component::popover::Popover, linear_color_stop, linear_gradient,
};
use perihelion_core::{CapturedFrom, SentAttachmentLocator};
use perihelion_engine::snapshots::{Accessibility, SnapShotSource};

use super::*;
use crate::attachment_preview::{
    CARD_EDGE, PreviewResult, image_format, picture_bytes, picture_of, read_sent_bytes,
};

const WIDTH: f32 = 208.;
const HEIGHT: f32 = 112.;
/// The longest saved source a message may hold: an icon and a window's text.
const SOURCE_LIMIT: usize = 512 * 1024;
/// How long the copy button says it has copied.
const COPIED_FOR: Duration = Duration::from_secs(2);

/// Where the file of a captured picture is.
#[derive(Clone)]
pub(super) enum PictureAt {
    Draft(PathBuf),
    /// A sent one, with the chat's folder.
    Sent(SentAttachmentLocator, PathBuf),
}

impl PictureAt {
    fn bytes(&self) -> PreviewResult<Vec<u8>> {
        match self {
            Self::Draft(path) => picture_bytes(path),
            Self::Sent(locator, workdir) => read_sent_bytes(locator, workdir),
        }
    }
}

/// A picture last copied with its source. The system's clipboard only gets the
/// picture; pasted back into a composer, it is a capture again.
pub(super) struct Copied {
    bytes: Vec<u8>,
    source: Arc<SnapShotSource>,
}

/// What the buttons of one captured picture need.
#[derive(Clone)]
pub(super) struct Shown {
    pub(super) source: Arc<SnapShotSource>,
    /// The app's icon, read from the source once.
    icon: Option<Arc<Image>>,
    /// None when there is no file to copy.
    pub(super) picture: Option<PictureAt>,
    pub(super) workspace: WeakEntity<Workspace>,
    /// The copy button that has just copied.
    pub(super) copied: Rc<RefCell<Option<SharedString>>>,
}

/// What a source tells of the window's text: a tree as JSON, else the text.
pub(super) fn details(source: &SnapShotSource) -> Option<(String, bool)> {
    match source.accessibility.as_ref()? {
        tree @ Accessibility::ElementTree { .. } => {
            Some((serde_json::to_string_pretty(tree).ok()?, true))
        }
        Accessibility::FlatText { text, .. } => {
            let text = text.trim();
            (!text.is_empty()).then(|| (text.to_owned(), false))
        }
    }
}

/// [`details`] drawn, or why there is nothing to draw.
pub(super) fn data_view(
    key: &str,
    source: &SnapShotSource,
    max_height: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let muted = cx.theme().muted_foreground;
    let content = match details(source) {
        Some((json, true)) => {
            // No line of pretty JSON can close the fence.
            let fenced = format!("```json\n{json}\n```");
            let id = SharedString::from(format!("snapshot-json-{key}-{}", source.captured_at));
            let state =
                window.use_keyed_state(id, cx, move |_, cx| TextViewState::markdown(&fenced, cx));
            inline_media::assistant_markdown(&state, cx).into_any_element()
        }
        Some((text, false)) => div()
            .font_family(cx.theme().mono_font_family.clone())
            .child(text)
            .into_any_element(),
        None => div()
            .text_color(muted)
            .child(if source.accessibility.is_some() {
                "Structured accessibility elements were included, but they have no readable \
                 names or values."
            } else {
                "The app or capture backend did not provide verified accessibility data."
            })
            .into_any_element(),
    };
    let scroll = div()
        .id(SharedString::from(format!("snapshot-scroll-{key}")))
        .overflow_y_scroll()
        .max_h(max_height)
        .p_2()
        .child(content);
    let marked = div()
        .id(SharedString::from(format!("snapshot-data-{key}")))
        .test_support()
        .child(scroll);
    div()
        .rounded(cx.theme().radius)
        .bg(theme::palette(cx).inset)
        .text_xs()
        .child(marked)
}

impl Shown {
    /// "Copy snapshot", when there is a picture to copy.
    pub(super) fn copy_button(&self, key: &str) -> Option<Button> {
        let at = self.picture.clone()?;
        let key = SharedString::from(format!("snapshot-copy-{key}"));
        let copied = self.copied.borrow().as_ref() == Some(&key);
        let label = if copied { "Copied" } else { "Copy snapshot" };
        let (shown, this) = (self.clone(), key.clone());
        Some(
            Button::new(key)
                .ghost()
                .xsmall()
                .icon(if copied {
                    IconName::Check
                } else {
                    IconName::Copy
                })
                .disabled(copied)
                .accessibility_label(label)
                .tooltip(label)
                .on_click(move |_, _, cx| {
                    let (at, source, key) = (at.clone(), shown.source.clone(), this.clone());
                    let _ = shown.workspace.update(cx, |workspace, cx| {
                        workspace.copy_snapshot(at, source, key, cx)
                    });
                }),
        )
    }

    /// The button that opens "Accessibility data".
    pub(super) fn contents_button(&self, key: &str) -> Popover {
        let included = self.source.accessibility.is_some();
        let label = if included {
            "View accessibility data"
        } else {
            "No accessibility data"
        };
        let shown = self.clone();
        let key = key.to_owned();
        Popover::new(SharedString::from(format!("snapshot-popover-{key}")))
            .trigger(
                Button::new(SharedString::from(format!("snapshot-contents-{key}")))
                    .ghost()
                    .xsmall()
                    .icon(if included {
                        IconName::FileText
                    } else {
                        IconName::Image
                    })
                    .accessibility_label(label)
                    .tooltip(if included {
                        "Accessibility data"
                    } else {
                        label
                    }),
            )
            .content(move |_, window, cx| {
                v_flex()
                    .w(px(360.))
                    .gap_2()
                    .child(
                        h_flex()
                            .justify_between()
                            .gap_2()
                            .child(div().text_sm().child("Accessibility data"))
                            .children(shown.copy_button(&key)),
                    )
                    .child(data_view(&key, &shown.source, px(256.), window, cx))
            })
    }
}

impl Workspace {
    pub(super) fn snapshot_shown(
        &self,
        source: Arc<SnapShotSource>,
        picture: Option<PictureAt>,
        cx: &mut Context<Self>,
    ) -> Shown {
        let mut icons = self.attachment_previews.icons.borrow_mut();
        let known = icons.iter().find(|(of, _)| Arc::ptr_eq(of, &source));
        let icon = match known {
            Some((_, icon)) => icon.clone(),
            None => {
                let icon = (source.app_icon.as_deref()).and_then(crate::snapshot::icon::image);
                icons.push((source.clone(), icon.clone()));
                icon
            }
        };
        Shown {
            source,
            icon,
            picture,
            workspace: cx.weak_entity(),
            copied: self.attachment_previews.copied_mark.clone(),
        }
    }

    fn copy_snapshot(
        &mut self,
        at: PictureAt,
        source: Arc<SnapShotSource>,
        key: SharedString,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let read = cx.background_spawn(async move { at.bytes() }).await;
            let copied = this.update(cx, |this, cx| {
                let picture = read.ok().and_then(|bytes| {
                    let format = match image::guess_format(&bytes).ok()? {
                        image::ImageFormat::Png => ImageFormat::Png,
                        image::ImageFormat::Jpeg => ImageFormat::Jpeg,
                        image::ImageFormat::WebP => ImageFormat::Webp,
                        _ => return None,
                    };
                    Some((format, bytes))
                });
                let Some((format, bytes)) = picture else {
                    this.fail("Couldn't copy the snapshot", "Its picture is gone.");
                    cx.notify();
                    return None;
                };
                let image = Image::from_bytes(format, bytes.clone());
                cx.write_to_clipboard(ClipboardItem::new_image(&image));
                this.attachment_previews.copied = Some(Copied { bytes, source });
                let mark = this.attachment_previews.copied_mark.clone();
                *mark.borrow_mut() = Some(key.clone());
                cx.refresh_windows();
                Some((mark, key))
            });
            let Ok(Some((mark, key))) = copied else {
                return;
            };
            cx.background_executor().timer(COPIED_FOR).await;
            if mark.borrow().as_ref() == Some(&key) {
                mark.borrow_mut().take();
                cx.update(|cx| cx.refresh_windows());
            }
        })
        .detach();
    }

    /// Gives a pasted picture its source back if it is the one copied last.
    pub(super) fn restore_copied(&mut self, path: &Path, workdir: &Path, bytes: &[u8]) {
        let Some(copied) = &self.attachment_previews.copied else {
            return;
        };
        if copied.bytes == bytes
            && let Some(origin) =
                (self.attachment_origins).get_mut(&util::attachment_label(path, workdir))
        {
            origin.snap = Some(copied.source.clone());
        }
    }
}

/// Text from another app without what would reorder or break a line.
pub(super) fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(160)
        .collect()
}

/// The source a sent picture was saved with, or what the message itself says.
pub(super) fn sent_source(from: &CapturedFrom) -> SnapShotSource {
    let saved = (from.source.as_deref())
        .filter(|json| json.len() <= SOURCE_LIMIT)
        .and_then(|json| serde_json::from_str(json).ok());
    saved.unwrap_or_else(|| SnapShotSource {
        app_name: from.app_name.clone(),
        window_title: from.window_title.clone(),
        captured_at: 0,
        app_identifier: None,
        app_icon: None,
        accessibility: None,
    })
}

/// A card: `picture` fills it, and along its foot stand the app's icon, its
/// name and the window's title.
pub(super) fn snapshot_card(key: &str, picture: AnyElement, shown: &Shown, cx: &App) -> Div {
    let source = &shown.source;
    let app = clean(&source.app_name);
    let title = clean(&source.window_title);
    let title = if title.trim().is_empty() {
        "Captured window".to_owned()
    } else {
        title
    };
    let white = gpui_kit::white();
    let icon = match shown.icon.clone() {
        Some(icon) => div()
            .id(SharedString::from(format!("snapshot-icon-{key}")))
            .test_support()
            .flex_none()
            .child(img(icon).size(px(28.)).rounded_md()),
        None => div()
            .id(SharedString::from(format!("snapshot-letter-{key}")))
            .test_support()
            .flex()
            .flex_none()
            .size(px(28.))
            .items_center()
            .justify_center()
            .rounded_md()
            .bg(white.opacity(0.2))
            .text_xs()
            .text_color(white)
            .child(
                app.chars()
                    .take(1)
                    .flat_map(char::to_uppercase)
                    .collect::<String>(),
            ),
    };
    let foot = h_flex()
        .absolute()
        .bottom_0()
        .left_0()
        .right_0()
        .gap_1p5()
        .px_2()
        .pt_6()
        .pb_2()
        .rounded_b(px(7.))
        .bg(linear_gradient(
            0.,
            linear_color_stop(gpui_kit::black().opacity(0.85), 0.),
            linear_color_stop(gpui_kit::black().opacity(0.), 1.),
        ))
        .child(icon)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .text_xs()
                .child(
                    h_flex()
                        .gap_1p5()
                        .min_w_0()
                        .child(div().min_w_0().truncate().text_color(white).child(app))
                        // Its click is not the picture's.
                        .child(
                            div()
                                .occlude()
                                .flex_none()
                                .text_color(white)
                                .child(shown.contents_button(key)),
                        ),
                )
                .child(div().truncate().text_color(white.opacity(0.7)).child(title)),
        );
    div()
        .relative()
        .flex_none()
        .w(px(WIDTH))
        .h(px(HEIGHT))
        .overflow_hidden()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(theme::palette(cx).inset)
        .child(picture)
        .child(foot)
}

/// `frame` filling a card.
pub(super) fn card_picture(source: impl Into<ImageSource>) -> gpui_kit::Img {
    img(source)
        .w(px(WIDTH - 2.))
        .h(px(HEIGHT - 2.))
        // A box does not cut its content to its corners.
        .rounded(px(7.))
        .object_fit(ObjectFit::Cover)
}

/// The small picture of a sent capture, read once and off the UI thread.
// shortcut: kept for the app's lifetime, a few hundred KB each; evict when
// chats with very many captures make that matter.
struct SentThumbnail;

impl Asset for SentThumbnail {
    /// The chat's folder and the saved locator.
    type Source = (PathBuf, String);
    type Output = Option<Arc<RenderImage>>;

    // An `async fn` would hold the `&mut App`, which is not `Send`.
    #[allow(clippy::manual_async_fn)]
    fn load(
        (workdir, locator): Self::Source,
        _: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        async move {
            let locator: SentAttachmentLocator = serde_json::from_str(&locator).ok()?;
            let format = image_format(Path::new(&locator.relative_path))?;
            let bytes = read_sent_bytes(&locator, &workdir).ok()?;
            Some(picture_of(bytes, format, CARD_EDGE).ok()?.frame)
        }
    }
}

pub(super) fn sent_thumbnail(locator: &SentAttachmentLocator, workdir: &Path) -> ImageSource {
    let key = (
        workdir.to_path_buf(),
        serde_json::to_string(locator).unwrap_or_default(),
    );
    ImageSource::Custom(Arc::new(move |window, cx| {
        window
            .use_asset::<SentThumbnail>(&key, cx)
            .flatten()
            .map(Ok)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use perihelion_engine::snapshots::Node;

    #[test]
    fn a_tree_is_shown_as_json_and_text_as_it_is() {
        let mut source = sent_source(&CapturedFrom {
            app_name: "Editor".into(),
            window_title: "main.rs".into(),
            source: Some("{".into()),
        });
        assert_eq!(details(&source), None);
        source.accessibility = Some(Accessibility::FlatText {
            text: "  Hello\n".into(),
            truncated: false,
        });
        assert_eq!(details(&source), Some(("Hello".into(), false)));
        source.accessibility = Some(Accessibility::ElementTree {
            image_size: (10, 10),
            truncated: false,
            root: Node {
                role: "window".into(),
                name: Some("```".into()),
                value: None,
                description: None,
                bounds: None,
                state: Default::default(),
                actions: Vec::new(),
                children: Vec::new(),
            },
        });
        let (json, tree) = details(&source).unwrap();
        assert!(tree && json.contains("element-tree"));
        assert!(!json.lines().any(|line| line.starts_with("```")));
    }
}
