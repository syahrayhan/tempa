//! "Add project": one dialog for every way a project gets into Perihelion, opened
//! from the sidebar, the command palette and the menu of a blank chat.

use gpui_kit::component::{WindowExt as _, button::ButtonCustomVariant, switch::Switch};
use perihelion_engine::{default_clone_destination, project_folder_name};

use super::*;

/// The page of the dialog on screen.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Sources,
    NewProject,
    Clone,
}

/// The dialog's contents.
struct AddProjectView {
    owner: WeakEntity<Workspace>,
    /// The blank chat whose unsent message moves to the added project.
    draft: Option<ThreadId>,
    step: Step,
    name: Entity<InputState>,
    /// Also create a private GitHub repository. Off until the user asks.
    publish: bool,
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
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Project name"));
        let url =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://github.com/owner/repo"));
        let folder = cx.new(|cx| InputState::new(window, cx).placeholder("Destination folder"));
        let subscriptions =
            vec![
                cx.subscribe_in(
                    &name,
                    window,
                    |this, _, event: &InputEvent, window, cx| match event {
                        InputEvent::Change => {
                            this.error = None;
                            cx.notify();
                        }
                        InputEvent::PressEnter { .. } => this.create(window, cx),
                        _ => {}
                    },
                ),
                cx.subscribe_in(&url, window, |this, url, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Change if !this.folder_typed => {
                            let url = url.read(cx).value().trim().to_string();
                            let to = match this.owner.upgrade() {
                                Some(owner) if !url.is_empty() => {
                                    let settings = &owner.read(cx).settings;
                                    default_clone_destination(
                                        &url,
                                        &settings.add_project_base,
                                        settings.clone_into_host_folders,
                                    )
                                }
                                _ => String::new(),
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
            name,
            publish: false,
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
        match step {
            Step::Sources => {}
            Step::NewProject => self.name.update(cx, |name, cx| name.focus(window, cx)),
            Step::Clone => self.url.update(cx, |url, cx| url.focus(window, cx)),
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
                let to = picked_destination(path, &this.url.read(cx).value());
                let to = to.to_string_lossy().into_owned();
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
        let url = match perihelion_git::parse_clone_url(&url) {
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

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.error = Some("Enter a project name.".into());
            cx.notify();
            return;
        }
        window.close_dialog(cx);
        let (publish, draft) = (self.publish, self.draft.clone());
        let _ = self.owner.update(cx, |owner, cx| {
            owner.create_new_project(name, publish, draft, window, cx)
        });
    }

    fn new_project_form(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let root = self
            .owner
            .upgrade()
            .map(|owner| owner.read(cx).engine.new_projects_root());
        let name = self.name.read(cx).value().trim().to_string();
        let preview = root.map(|root| {
            if name.is_empty() {
                format!("Goes in {}", root.display())
            } else {
                format!(
                    "Creates {}",
                    root.join(project_folder_name(&name)).display()
                )
            }
        });
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_sm().font_medium().child("Project name"))
                    .child(Input::new(&self.name).id("new-project-name"))
                    .children(preview.map(|preview| {
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(preview)
                    })),
            )
            .child(
                Switch::new("new-project-publish")
                    .label("Create private repository on GitHub")
                    .checked(self.publish)
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.publish = *checked;
                        cx.notify();
                    })),
            )
            .children(self.error_line(cx))
            .child(
                self.actions(
                    Button::new("new-project-create")
                        .primary()
                        .label("Create")
                        .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                    cx,
                ),
            )
    }

    fn sources(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        v_flex()
            .gap_1()
            .child(
                source(
                    "add-new-project",
                    IconName::FolderGit2,
                    "New project",
                    "Start a new Git repository from a name",
                    cx,
                )
                .on_click(
                    cx.listener(|this, _, window, cx| this.show(Step::NewProject, window, cx)),
                ),
            )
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
            Step::NewProject => self.new_project_form(cx),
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
        self.add_project_dialog(draft, Step::Sources, window, cx);
    }

    /// Opens the dialog at the way the command palette picked.
    pub(super) fn add_project_from(
        &mut self,
        source: crate::command_palette::AddSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::command_palette::AddSource;
        match source {
            AddSource::New => self.open_new_project(window, cx),
            AddSource::Clone => {
                self.add_project_dialog(None, Step::Clone, window, cx);
            }
            AddSource::Folder => {
                let view = self.add_project_dialog(None, Step::Sources, window, cx);
                view.update(cx, |view, cx| view.choose_folder(window, cx));
            }
        }
    }

    /// Opens the same dialog on the "New project" page.
    pub(super) fn open_new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_project_dialog(None, Step::NewProject, window, cx);
    }

    fn add_project_dialog(
        &mut self,
        draft: Option<ThreadId>,
        step: Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<AddProjectView> {
        let owner = cx.entity().downgrade();
        let view = cx.new(|cx| AddProjectView::new(owner, draft, window, cx));
        window.open_dialog(cx, {
            let view = view.clone();
            move |dialog, window, _| {
                dialog
                    .title("Add project")
                    .w((window.viewport_size().width - px(42.)).clamp(px(268.), px(480.)))
                    .child(view.clone())
            }
        });
        // After the dialog, so the field's focus is not taken back by it.
        view.update(cx, |view, cx| view.show(step, window, cx));
        view
    }

    /// Makes the folder and repository in the background, then opens a chat.
    /// `publish` also creates a private GitHub repository.
    fn create_new_project(
        &mut self,
        name: String,
        publish: bool,
        draft: Option<ThreadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let progress = SharedString::from(format!("Creating {name}…"));
        self.progress(progress.clone());
        cx.notify();
        let engine = self.engine.clone();
        let task = cx.background_spawn(async move {
            engine.create_new_project(&name, publish.then_some("gh"))
        });
        cx.spawn_in(window, async move |this, cx| {
            let created = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match created {
                    Ok(created) => {
                        if this.notice.as_ref() == Some(&progress) {
                            this.notice = None;
                        }
                        this.reload_projects();
                        if draft.is_some() {
                            this.moving_draft = draft;
                        }
                        this.new_thread(&created.project.id, window, cx);
                        if !created.warnings.is_empty() {
                            let said = created.warnings.join(" ");
                            this.keep_line(super::toasts::Kind::Warning, said);
                        }
                    }
                    Err(error) => this.fail("Couldn't create the project", error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Where `url` is cloned when `picked` was chosen: its own folder inside it,
/// unless `picked` already has the repository's name, as T3 Code.
fn picked_destination(picked: PathBuf, url: &str) -> PathBuf {
    let name = perihelion_git::clone_folder_name(url);
    if picked.file_name().is_some_and(|own| own == name.as_str()) {
        picked
    } else {
        picked.join(name)
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_new_project_is_private_to_the_machine_unless_asked(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            owner.update(app, |owner, cx| owner.open_add_project(None, window, cx));
            window.render_frame(app);
            window.click("add-new-project", app);
            window.render_frame(app);
            for key in ["a", "p", "p"] {
                window.press(key, app);
            }
            window.render_frame(app);
            window.click("new-project-create", app);
        })
        .unwrap();
        cx.run_until_parked();
        let root = owner.read_with(cx, |owner, _| {
            let entry = owner
                .projects
                .iter()
                .find(|entry| entry.project.name == "app")
                .expect("the new project is listed");
            std::path::PathBuf::from(&entry.project.root_path)
        });
        assert!(root.join("README.md").exists());
        assert_eq!(
            perihelion_git::detect_pr_host(&root),
            perihelion_git::PrHost::Other,
            "no remote was created"
        );
    }

    #[gpui_kit::test]
    fn local_folder_asks_for_a_folder(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            owner.update(app, |owner, cx| owner.open_add_project(None, window, cx));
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

    #[test]
    fn a_picked_folder_named_like_the_repository_is_the_destination() {
        let url = "https://github.com/o/site.git";
        let to = |picked: &str| super::picked_destination(picked.into(), url);
        assert_eq!(to("/code"), std::path::Path::new("/code/site"));
        assert_eq!(to("/code/site"), std::path::Path::new("/code/site"));
        assert_eq!(to("/code/Site"), std::path::Path::new("/code/Site/site"));
    }
}
