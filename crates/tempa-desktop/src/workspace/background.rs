//! What the appearance settings put around the conversation: the user's
//! background image, and the saved looks once Settings is left.

use gpui_kit::{
    AnyElement, Context, IntoElement as _, ObjectFit, ParentElement as _, Styled as _,
    StyledImage as _, div, img,
};

use super::{Panel, Workspace};

/// T3 leaves the image's strength to a theme's CSS. Tempa has none, so it is
/// dimmed to keep the text over it readable.
const OPACITY: f32 = 0.35;

impl Workspace {
    /// Every way out of Settings changes `panel`, so this catches them all.
    pub(super) fn leave_theme_editor(&mut self, cx: &mut Context<Self>) {
        if self.panel != Panel::Settings
            && let Some((view, _)) = &self.settings_view
        {
            view.update(cx, |view, cx| view.park_theme_editor(cx));
        }
    }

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

#[cfg(test)]
mod tests {
    use gpui_kit::component::{ActiveTheme as _, Root, ThemeMode};
    use gpui_kit::{AppContext as _, Entity, TestAppContext, px, size};
    use tempa_engine::Engine;

    use super::super::{Panel, Workspace};
    use crate::settings_view::SettingsView;

    fn settings_view(workspace: &Entity<Workspace>, cx: &gpui_kit::App) -> Entity<SettingsView> {
        workspace.read(cx).settings_view.as_ref().unwrap().0.clone()
    }

    #[gpui_kit::test]
    fn leaving_settings_restores_the_saved_look_and_keeps_the_unsaved_theme(
        cx: &mut TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
            // As `main` does before the first window.
            let settings = engine.settings().unwrap();
            crate::theme::apply_settings(&settings, &[], ThemeMode::Dark, None, app);
        });
        let open = |cx: &mut TestAppContext| {
            let (engine, path) = (engine.clone(), data.path().to_path_buf());
            let mut owner = None;
            let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
                let entity = app.new(|cx| Workspace::new(engine, path, window, cx));
                owner = Some(entity.clone());
                Root::new(entity, window, app)
            });
            cx.run_until_parked();
            (frame, owner.unwrap())
        };
        let background = |cx: &mut TestAppContext| cx.update(|app| app.theme().background);
        let (frame, owner) = open(cx);
        cx.update_window(frame.into(), |_, window, app| {
            owner.update(app, |this, cx| this.open_settings(window, cx));
        })
        .unwrap();
        let saved = background(cx);
        cx.update_window(frame.into(), |_, window, app| {
            settings_view(&owner, app).update(app, |view, cx| {
                view.leave_a_theme_unsaved(window, cx);
            });
        })
        .unwrap();
        let edited = background(cx);
        assert_ne!(edited, saved);

        // Back to the chat.
        cx.update_window(frame.into(), |_, window, app| {
            owner.update(app, |this, cx| this.open_settings(window, cx));
            assert!(owner.read(app).panel == Panel::Chat);
        })
        .unwrap();
        assert_eq!(background(cx), saved);

        // Reopening shows the edits and previews them again.
        cx.update_window(frame.into(), |_, window, app| {
            owner.update(app, |this, cx| this.open_settings(window, cx));
            settings_view(&owner, app).update(app, |view, cx| {
                assert_eq!(
                    view.theme_in_editor(window, cx).as_deref(),
                    Some("Half done")
                );
            });
        })
        .unwrap();
        assert_eq!(background(cx), edited);

        // Another panel.
        cx.update_window(frame.into(), |_, _, app| {
            owner.update(app, |this, cx| this.toggle_board(cx));
        })
        .unwrap();
        assert_eq!(background(cx), saved);

        // Closing the window.
        cx.update_window(frame.into(), |_, window, app| {
            owner.update(app, |this, cx| this.open_settings(window, cx));
            settings_view(&owner, app).update(app, |view, cx| {
                view.theme_in_editor(window, cx);
            });
        })
        .unwrap();
        assert_eq!(background(cx), edited);
        drop(owner);
        cx.update_window(frame.into(), |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(background(cx), saved);

        let (frame, owner) = open(cx);
        cx.update_window(frame.into(), |_, window, app| {
            owner.update(app, |this, cx| this.open_settings(window, cx));
            settings_view(&owner, app).update(app, |view, cx| {
                assert_eq!(
                    view.theme_in_editor(window, cx).as_deref(),
                    Some("Half done")
                );
            });
        })
        .unwrap();
    }
}
