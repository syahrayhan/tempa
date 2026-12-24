//! "Add project": one dialog for every way a project gets into Tempa, opened
//! from the sidebar, the command palette and the menu of a blank chat.

use gpui_kit::component::{WindowExt as _, button::ButtonCustomVariant};
use tempa_engine::default_clone_destination;

use super::*;

/// The page of the dialog on screen.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Sources,
    Clone,
}

/// The dialog's contents.
struct AddProjectView {
    owner: WeakEntity<Workspace>,
    /// The blank chat whose unsent message moves to the added project.
    draft: Option<ThreadId>,
    step: Step,
    url: Entity<InputState>,
    folder: Entity<InputState>,
    /// The user typed a folder, so the URL no longer decides it.
    folder_typed: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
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

impl AddProjectView {
    fn new(
        owner: WeakEntity<Workspace>,
        draft: Option<ThreadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let url =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://github.com/owner/repo"));
        let folder = cx.new(|cx| InputState::new(window, cx).placeholder("Destination folder"));
        let subscriptions =
            vec![
                cx.subscribe_in(&url, window, |this, url, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Change if !this.folder_typed => {
                            let url = url.read(cx).value().trim().to_string();
                            let to = if url.is_empty() {
                                String::new()
                            } else {
                                default_clone_destination(&url)
                            };
                            this.folder
                                .update(cx, |folder, cx| folder.set_value(to, window, cx));
                            this.error = None;
                            cx.notify();
                        }
                        InputEvent::PressEnter { .. } => this.clone_repository(window, cx),
                        _ => {}
                    }
                }),
                cx.subscribe_in(
                    &folder,
                    window,
                    |this, folder, event: &InputEvent, window, cx| {
                        match event {
                            // `set_value` is silent, so a change is the user's typing.
                            InputEvent::Change => {
                                this.folder_typed = !folder.read(cx).value().is_empty();
                                this.error = None;
                                cx.notify();
                            }
                            InputEvent::PressEnter { .. } => this.clone_repository(window, cx),
                            _ => {}
                        }
                    },
                ),
            ];
        Self {
            owner,
            draft,
            step: Step::Sources,
            url,
            folder,
            folder_typed: false,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn show(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        self.step = step;
        self.error = None;
        if step == Step::Clone {
            self.url.update(cx, |url, cx| url.focus(window, cx));
        }
        cx.notify();
    }

    /// Asks for the folder the clone goes into.
    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                // The repository gets its own folder inside the one picked.
                let name = tempa_git::clone_folder_name(&this.url.read(cx).value());
                let to = path.join(name).to_string_lossy().into_owned();
                this.folder_typed = true;
                this.folder
                    .update(cx, |folder, cx| folder.set_value(to, window, cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn clone_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.url.read(cx).value().to_string();
        let url = match tempa_git::parse_clone_url(&url) {
            Ok(url) => url,
            Err(error) => {
                self.error = Some(error.to_string().into());
                cx.notify();
                return;
            }
        };
        let folder = self.folder.read(cx).value().trim().to_string();
        if folder.is_empty() {
            self.error = Some("Choose a destination folder.".into());
            cx.notify();
            return;
        }
        window.close_dialog(cx);
        let _ = self
            .owner
            .update(cx, |owner, cx| owner.start_clone(url, folder, cx));
    }

    fn sources(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        v_flex()
            .gap_1()
            .child(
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
            .child(
                source(
                    "add-git-url",
                    IconName::Link,
                    "Git URL",
                    "Clone from a remote URL",
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.show(Step::Clone, window, cx))),
            )
    }

    /// The row under a form: back to the list, and the form's own button.
    fn actions(&self, submit: Button, cx: &mut Context<Self>) -> gpui_kit::Div {
        h_flex()
            .justify_between()
            .child(
                Button::new("add-back").ghost().label("Back").on_click(
                    cx.listener(|this, _, window, cx| this.show(Step::Sources, window, cx)),
                ),
            )
            .child(submit)
    }

    fn error_line(&self, cx: &App) -> Option<gpui_kit::Div> {
        let error = self.error.clone()?;
        Some(div().text_xs().text_color(cx.theme().danger).child(error))
    }

    fn clone_form(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_sm().font_medium().child("Git URL"))
                    .child(Input::new(&self.url).id("clone-url")),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_sm().font_medium().child("Clone into"))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.folder).id("clone-folder")),
                            )
                            .child(
                                Button::new("clone-choose")
                                    .outline()
                                    .label("Choose…")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.choose_folder(window, cx)
                                    })),
                            ),
                    ),
            )
            .children(self.error_line(cx))
            .child(
                self.actions(
                    Button::new("clone-start")
                        .primary()
                        .label("Clone")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.clone_repository(window, cx)),
                        ),
                    cx,
                ),
            )
    }
}

impl Render for AddProjectView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.step {
            Step::Sources => self.sources(cx),
            Step::Clone => self.clone_form(cx),
        }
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
        let view = cx.new(|cx| AddProjectView::new(owner, draft, window, cx));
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
