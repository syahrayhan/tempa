//! The user's background image behind the conversation.

use gpui_kit::{
    AnyElement, IntoElement as _, ObjectFit, ParentElement as _, Styled as _, StyledImage as _,
    div, img,
};

use super::Workspace;

/// T3 leaves the image's strength to a theme's CSS. Tempa has none, so it is
/// dimmed to keep the text over it readable.
const OPACITY: f32 = 0.35;

impl Workspace {
    /// Covers the conversation, under everything in it.
    pub(super) fn render_background(&self) -> Option<AnyElement> {
        let name = self.settings.background_image.as_deref()?;
        let image = img(self.engine.background_image_path(name))
            .size_full()
            .object_fit(ObjectFit::Cover);
        Some(
            div()
                .absolute()
                .size_full()
                .overflow_hidden()
                .opacity(OPACITY)
                .child(image)
                .into_any_element(),
        )
    }
}
