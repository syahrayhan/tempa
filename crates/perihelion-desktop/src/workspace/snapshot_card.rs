//! The card of a captured picture, in the composer and in a sent message
//! (T3 Code's `SnapShotAttachmentDetails.tsx`, MIT).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::{
    Asset, Div, ImageSource, ObjectFit, RenderImage, StyledImage as _, base::TestSupportExt as _,
    linear_color_stop, linear_gradient,
};
use perihelion_core::{CapturedFrom, SentAttachmentLocator};
use perihelion_engine::snapshots::SnapShotSource;

use super::*;
use crate::attachment_preview::{CARD_EDGE, image_format, picture_of, read_sent_bytes};

const WIDTH: f32 = 208.;
const HEIGHT: f32 = 112.;
/// The longest saved source a message may hold: an icon and a window's text.
const SOURCE_LIMIT: usize = 512 * 1024;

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
pub(super) fn snapshot_card(
    key: &str,
    picture: AnyElement,
    source: &SnapShotSource,
    cx: &App,
) -> Div {
    let app = clean(&source.app_name);
    let title = clean(&source.window_title);
    let title = if title.trim().is_empty() {
        "Captured window".to_owned()
    } else {
        title
    };
    let white = gpui_kit::white();
    let icon = source
        .app_icon
        .as_deref()
        .and_then(crate::snapshot::icon::image);
    let icon = match icon {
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
                .child(div().truncate().text_color(white).child(app))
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
