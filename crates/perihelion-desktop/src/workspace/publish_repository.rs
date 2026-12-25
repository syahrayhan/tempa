//! "Publish repository": puts a project's repository on GitHub. Nothing is
//! created until the user presses "Publish" here.

use std::path::{Path, PathBuf};

use gpui_kit::component::WindowExt as _;

use super::*;

struct PublishForm {
    owner: WeakEntity<Workspace>,
    dir: PathBuf,
    name: Entity<InputState>,
    private: bool,
    error: Option<SharedString>,
    _subscription: Subscription,
}

impl PublishForm {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.error = Some("Enter a repository name.".into());
            cx.notify();
            return;
        }
        window.close_dialog(cx);
        let (dir, private) = (self.dir.clone(), self.private);
        let _ = self.owner.update(cx, |owner, cx| {
            owner.publish_repository(dir, name, private, window, cx)
        });
    }

    fn visibility(
        &self,
        id: &'static str,
        label: &'static str,
        private: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .outline()
            .label(label)
            .selected(self.private == private)
            // Public or private must be unmistakable.
            .when(self.private == private, |button| {
                button.icon(IconName::Check)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.private = private;
                cx.notify();
            }))
    }
}

impl PublishForm {
    fn buttons(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        h_flex()
            .w_full()
            .flex_wrap()
            .justify_end()
            .gap_2()
            .child(
                Button::new("publish-cancel")
                    .outline()
                    .label("Cancel")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("publish-start")
                    .primary()
                    .label("Publish")
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            )
    }
}

impl Render for PublishForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let title = |text: &'static str| div().text_sm().font_medium().child(text);
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(title("Repository"))
                    .child(Input::new(&self.name).id("publish-name"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("A name, or owner/name, on GitHub."),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(title("Visibility"))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(self.visibility("publish-private", "Private", true, cx))
                            .child(self.visibility("publish-public", "Public", false, cx)),
                    )
                    .child(div().text_xs().text_color(muted).child(if self.private {
                        "Only invited people"
                    } else {
                        "Anyone on the web"
                    })),
            )
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_xs().text_color(cx.theme().danger).child(error)),
            )
    }
}

impl Workspace {
    pub(super) fn open_publish(
        &mut self,
        root_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = PathBuf::from(root_path);
        let folder = dir
            .file_name()
            .map(|name| name.to_string_lossy().replace(' ', "-"))
            .unwrap_or_default();
        // GitHub names don't start with a dot or a dash.
        let folder = folder.trim_start_matches(['.', '-']).to_string();
        let owner = cx.entity().downgrade();
        let name = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("owner/name");
            state.set_value(folder, window, cx);
            state
        });
        let form = cx.new(|cx| {
            let subscription = cx.subscribe_in(
                &name,
                window,
                |this: &mut PublishForm, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    InputEvent::Change => {
                        this.error = None;
                        cx.notify();
                    }
                    _ => {}
                },
            );
            PublishForm {
                owner,
                dir,
                name,
                private: true,
                error: None,
                _subscription: subscription,
            }
        });
        crate::dialogs::form(window, cx, move |dialog, _, cx| {
            dialog
                .title("Publish repository")
                .width(px(448.))
                .child(form.clone())
                .footer(form.update(cx, |view, cx| view.buttons(cx)))
        });
    }

    /// Publishes the project of the chat on screen.
    pub(super) fn publish_open_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(root) = self
            .open
            .as_ref()
            .map(|open| open.project.root_path.clone())
        {
            self.open_publish(&root, window, cx);
        }
    }

    fn publish_repository(
        &mut self,
        dir: PathBuf,
        name: String,
        private: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some(format!("Publishing {name}…").into());
        cx.notify();
        let task = cx.background_spawn(async move {
            perihelion_git::publish_repository(Path::new(&dir), &name, private, "gh")
        });
        cx.spawn_in(window, async move |this, cx| {
            let published = task.await;
            let _ = this.update(cx, |this, cx| {
                match published {
                    Ok(()) => this.notice = Some("Repository published.".into()),
                    Err(error) => this.fail("Publish failed", error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    // An origin stops before `gh` runs, so nothing leaves the machine.
    #[gpui_kit::test]
    fn an_existing_origin_is_kept(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        let repo = tempfile::tempdir().unwrap();
        perihelion_git::init_repository(repo.path()).unwrap();
        let status = std::process::Command::new("git")
            .args(["remote", "add", "origin", "https://example.invalid/a.git"])
            .current_dir(repo.path())
            .status()
            .unwrap();
        assert!(status.success());
        let root = repo.path().to_string_lossy().into_owned();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| owner.open_publish(&root, window, cx));
            window.render_frame(app);
            window.click("publish-start", app);
        })
        .unwrap();
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| {
            let notice = owner.notice.clone().unwrap_or_default();
            assert!(notice.contains("already has an origin remote"), "{notice}");
        });
    }
}
