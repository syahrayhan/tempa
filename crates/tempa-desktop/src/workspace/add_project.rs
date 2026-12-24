//! "Add project": one dialog for every way a project gets into Tempa, opened
//! from the sidebar, the command palette and the menu of a blank chat.

use gpui_kit::component::{WindowExt as _, button::ButtonCustomVariant};

use super::*;

/// The dialog's contents.
struct AddProjectView {
    owner: WeakEntity<Workspace>,
    /// The blank chat whose unsent message moves to the added project.
    draft: Option<ThreadId>,
}

/// A line of the list of ways to add a project.
fn source(
    id: &'static str,
    icon: IconName,
    title: &'static str,
    detail: &'static str,
    cx: &App,
) -> Button {
    let palette = theme::palette(cx);
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .hover(cx.theme().list_hover)
                .active(cx.theme().list_hover),
        )
        .w_full()
        .h_auto()
        .justify_start()
        .p_2()
        .accessibility_label(format!("{title}: {detail}"))
        .child(
            h_flex()
                .w_full()
                .gap_3()
                .items_center()
                .child(Icon::new(icon).small().text_color(palette.text_secondary))
                .child(
                    v_flex()
                        .items_start()
                        .child(div().text_sm().child(title))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(detail),
                        ),
                ),
        )
}

impl Render for AddProjectView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex().gap_1().child(
            source(
                "add-local-folder",
                IconName::FolderPlus,
                "Local folder",
                "Browse a folder on disk",
                cx,
            )
            .on_click(cx.listener(|this, _, window, cx| {
                window.close_dialog(cx);
                let draft = this.draft.clone();
                let _ = this
                    .owner
                    .update(cx, |owner, cx| owner.open_folder_with(draft, window, cx));
            })),
        )
    }
}

impl Workspace {
    /// Opens "Add project". With `draft`, that chat's unsent message goes to
    /// the project chosen.
    pub(super) fn open_add_project(
        &mut self,
        draft: Option<ThreadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        let view = cx.new(|_| AddProjectView { owner, draft });
        window.open_dialog(cx, move |dialog, window, _| {
            dialog
                .title("Add project")
                .w((window.viewport_size().width - px(42.)).clamp(px(268.), px(480.)))
                .child(view.clone())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn local_folder_asks_for_a_folder(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click("add-project", app);
            window.render_frame(app);
            assert!(owner.read(app).open.is_some());
            window.click("add-local-folder", app);
            window.render_frame(app);
            assert!(!window.has_active_dialog(app));
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.did_prompt_for_paths());
    }
}
