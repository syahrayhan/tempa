//! What comes into the app from outside: `perihelion://` links, a second start
//! and the command line. All of it is untrusted: it decides what is shown, never what
//! is sent or run.

use std::path::Path;

use gpui_kit::{Global, WeakEntity};
use perihelion_engine::{AppCall, AppCommand, DeepLink, LinkedPrompt};
use perihelion_git::ItemRef;
use serde_json::Value;

use super::palette_extras::LinkAsk;
use super::util::starts_like_command;
use super::*;

/// Whether another app's link is a page to show.
pub(super) fn is_web_page(link: &str) -> bool {
    url::Url::parse(link).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

/// Something for the app's window.
pub enum Incoming {
    /// A `perihelion://` link, or a web link opened by another app.
    Link(String),
    /// A web page on this machine opened with the app, as [`opened_page`] gives it.
    Page(String),
    /// From a second start or the command line; it waits for an answer.
    Call(AppCall),
    /// `perihelion app` started this app for the folder.
    Folder(PathBuf),
    /// The command line changed chats or projects.
    Changed,
    /// A SnapShot, or why there is none.
    SnapShot(Result<Box<crate::snapshot::Captured>, String>),
}

/// The window it goes to, and what arrived before there was one.
#[derive(Default)]
struct Inbox {
    pending: Vec<Incoming>,
    /// A window is on its way, so nothing asks for another.
    opening: bool,
    window: Option<(AnyWindowHandle, WeakEntity<Workspace>)>,
}

impl Global for Inbox {}

/// Called when the app starts to open its window.
pub fn opening_window(cx: &mut App) {
    cx.default_global::<Inbox>().opening = true;
}

/// Called when that window could not be opened: what comes in next asks for another.
pub fn opening_failed(cx: &mut App) {
    cx.default_global::<Inbox>().opening = false;
}

/// Hands `what` to the app's window, or keeps it until there is one. True when there is
/// none, neither here nor on its way: the caller opens one.
pub fn receive(what: Incoming, cx: &mut App) -> bool {
    // The window that shows a capture's flash is not one to take anything.
    let none = (cx.windows().iter()).all(|window| crate::snapshot::is_overlay(*window));
    let inbox = cx.default_global::<Inbox>();
    // The browser shows one page, so a later one takes an earlier one's place.
    if matches!(what, Incoming::Page(_)) {
        (inbox.pending).retain(|earlier| !matches!(earlier, Incoming::Page(_)));
    }
    inbox.pending.push(what);
    let wanted = none && !inbox.opening;
    cx.defer(flush);
    wanted
}

/// The window that takes what comes in, once there is one.
pub(crate) fn incoming_window(cx: &App) -> Option<AnyWindowHandle> {
    let inbox = cx.try_global::<Inbox>()?;
    inbox.window.as_ref().map(|(window, _)| *window)
}

/// `view`'s window takes what comes in from now on.
pub fn take_incoming(window: AnyWindowHandle, view: &Entity<Workspace>, cx: &mut App) {
    let inbox = cx.default_global::<Inbox>();
    inbox.opening = false;
    inbox.window = Some((window, view.downgrade()));
    cx.defer(flush);
}

fn flush(cx: &mut App) {
    let inbox = cx.default_global::<Inbox>();
    if inbox.pending.is_empty() {
        return;
    }
    let Some((window, view)) = inbox.window.clone() else {
        return;
    };
    let Some(view) = view.upgrade() else {
        return;
    };
    // A window that is closing keeps them for the next one.
    let _ = window.update(cx, |_, window, cx| {
        let mut to_front = false;
        for what in std::mem::take(&mut cx.default_global::<Inbox>().pending) {
            // A script's own commands do not take the focus from its terminal.
            to_front |= !matches!(what, Incoming::Changed | Incoming::SnapShot(Err(_)));
            view.update(cx, |view, cx| view.take(what, window, cx));
        }
        if to_front {
            window.activate_window();
            cx.activate(true);
        }
    });
}

impl Workspace {
    fn take(&mut self, what: Incoming, window: &mut Window, cx: &mut Context<Self>) {
        match what {
            Incoming::Link(link) if is_web_page(&link) => self.open_outside_page(link, window, cx),
            Incoming::Link(link) => self.open_deep_link(&link, window, cx),
            Incoming::Page(page) => self.show_page(page, window, cx),
            Incoming::Call(call) if matches!(call.command, AppCommand::Mcp { .. }) => {
                self.take_outside_call(call, window, cx);
            }
            Incoming::Call(call) => {
                let command = call.command.clone();
                let done = self.run_window_command(command, window, cx);
                call.answer(done);
            }
            Incoming::Folder(folder) => {
                self.add_linked_folder(folder, LinkAsk::default(), window, cx)
            }
            Incoming::Changed => self.reload_projects(),
            Incoming::SnapShot(captured) => self.take_snapshot(captured, window, cx),
        }
        cx.notify();
    }

    fn run_window_command(
        &mut self,
        command: AppCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        match command {
            AppCommand::Activate => {}
            AppCommand::Open { link } => self.open_deep_link(&link, window, cx),
            // The user named the folder in a terminal, as in the Add project dialog.
            AppCommand::App { path } => {
                if !path.is_absolute() || !path.is_dir() {
                    return Err(format!("There is no folder at {}.", path.display()));
                }
                self.add_linked_folder(path, LinkAsk::default(), window, cx);
            }
            command @ AppCommand::ThreadStart { .. } => {
                let catalog = self.every_agent();
                return self.engine.start_with_options(&command, &catalog);
            }
            AppCommand::ThreadSettle { id } => return self.cli_settle(id, true, cx),
            AppCommand::ThreadUnsettle { id } => return self.cli_settle(id, false, cx),
            AppCommand::ThreadSend { id, prompt, fresh } => {
                return self.cli_send(id, &prompt, fresh, cx);
            }
            AppCommand::ThreadConfigure {
                id,
                provider,
                model,
                options,
            } => return self.cli_configure(id, provider, model, &options, cx),
            _ => return Err("Perihelion cannot do that here.".into()),
        }
        Ok(Value::Null)
    }

    pub(super) fn open_deep_link(
        &mut self,
        link: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match perihelion_engine::parse_deep_link(link) {
            Err(reason) => self.error_line(reason),
            Ok(DeepLink::NewChat {
                prompt,
                project: None,
                wants,
            }) => {
                let repo = wants.repo.clone();
                let ask = LinkAsk { prompt, wants };
                if let Some(repo) = repo {
                    self.open_linked_repo(repo, ask, window, cx);
                } else if let Some(project) = self.home_project().or_else(|| self.scratch_project())
                {
                    self.linked_chat(project, ask, window, cx);
                }
            }
            Ok(DeepLink::NewChat {
                prompt,
                project: Some(path),
                wants,
            }) => self.open_linked_folder(path, LinkAsk { prompt, wants }, window, cx),
            Ok(DeepLink::Project { path }) => {
                self.open_linked_folder(path, LinkAsk::default(), window, cx)
            }
            Ok(DeepLink::Chat { thread, prompt }) => {
                if self.listed(&thread).is_none() {
                    // A chat made by another process since the last look.
                    self.reload_projects();
                }
                if self.listed(&thread).is_none() {
                    self.error_line("This link names a chat that is not here.");
                    return;
                }
                // A visit starts what waits in the queue; a link must not.
                self.open_thread_inner(&thread, false, window, cx);
                if let Some(prompt) = prompt {
                    self.fill_linked_prompt(&thread, prompt, window, cx);
                }
            }
        }
    }

    /// Shows the project at `path`. A folder that is not a project is only added
    /// when the user says so: a link may not make a folder trusted.
    fn open_linked_folder(
        &mut self,
        path: PathBuf,
        ask: LinkAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    path.canonicalize()
                        .ok()
                        // A link on the disk can lead to a folder with such a name.
                        .filter(|folder| {
                            folder.is_dir() && perihelion_engine::reads_as_it_is(folder)
                        })
                        .ok_or(path)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match found {
                    Err(path) => this
                        .error_line(format!("There is no folder to open at {}.", path.display())),
                    Ok(folder) => match this.project_at(&folder) {
                        Some(project) => this.linked_chat(project, ask, window, cx),
                        None => this.ask_to_add(folder, ask, window, cx),
                    },
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The listed project whose folder is `folder`, which is canonical.
    fn project_at(&self, folder: &Path) -> Option<ProjectId> {
        self.projects
            .iter()
            .filter(|entry| !entry.meta.archived)
            .find(|entry| Path::new(&entry.project.root_path) == folder)
            .map(|entry| entry.project.id.clone())
    }

    fn ask_to_add(
        &mut self,
        folder: PathBuf,
        ask: LinkAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // One question at a time: links cannot bury the window in them.
        if self.asking_to_add.upgrade().is_some() {
            self.notice = Some(
                "Answer the question about the first folder, then open the link again.".into(),
            );
            return;
        }
        let asking = std::rc::Rc::new(());
        self.asking_to_add = std::rc::Rc::downgrade(&asking);
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let _ = &asking;
            let (owner, folder, ask) = (owner.clone(), folder.clone(), ask.clone());
            alert
                .title("Add this folder as a project?")
                .description(format!(
                    "A link asks to open {}. Add it only if you know this folder: agents \
                     work in it, and its Git settings are read.",
                    folder.display()
                ))
                .confirm()
                .ok_text("Add project")
                .on_ok(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.add_linked_folder(folder.clone(), ask.clone(), window, cx)
                    });
                    true
                })
        });
    }

    fn add_linked_folder(
        &mut self,
        folder: PathBuf,
        ask: LinkAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let added = cx
                .background_spawn(async move { engine.add_project(&folder) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match added {
                    Ok(project) => {
                        this.reload_projects();
                        this.linked_chat(project.id, ask, window, cx);
                    }
                    Err(error) => this.fail("Couldn't add the project", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A new chat in `project`, with what the link asks for.
    pub(super) fn linked_chat(
        &mut self,
        project: ProjectId,
        ask: LinkAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ask.prompt.is_none() && ask.wants == Default::default() {
            return self.new_thread(&project, window, cx);
        }
        let on_screen = self
            .open
            .as_ref()
            .filter(|open| open.project.id == project && self.open_is_new(open))
            .filter(|_| self.current_draft(cx).label().is_none())
            .map(|open| open.thread.id.clone());
        if let Some(thread) = on_screen.or_else(|| self.empty_idle_thread(&project)) {
            self.open_thread_inner(&thread, false, window, cx);
            return self.take_link_ask(&thread, ask, window, cx);
        }
        self.new_chat_then(project, window, cx, move |this, thread, window, cx| {
            this.take_link_ask(thread, ask, window, cx)
        });
    }

    /// Makes a chat in `project`, shows it and does `then` with it.
    pub(super) fn new_chat_then(
        &mut self,
        project: ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &ThreadId, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let made = cx
                .background_spawn(async move {
                    let isolation = engine.default_isolation(&project);
                    let thread = engine
                        .create_unstarted_thread(&project, UNTITLED, isolation, false, None)?;
                    if let Err(error) = engine.snapshot_new_chat_project_default(&thread) {
                        log::warn!("couldn't apply chat defaults: {error}");
                    }
                    Ok::<_, perihelion_engine::Error>(thread)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match made {
                    Ok(thread) => {
                        this.reload_projects();
                        this.open_thread_inner(&thread.id, false, window, cx);
                        then(this, &thread.id, window, cx);
                    }
                    Err(error) => this.fail("Couldn't create the chat", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A web link another app opened, Perihelion being the default browser. A
    /// pull request of a project opens in the pull request view.
    pub(super) fn open_outside_page(
        &mut self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !is_web_page(&url) {
            return;
        }
        let pull = ItemRef::parse(&url)
            .filter(|item| !item.issue && self.settings.pull_request_links_open_in_app);
        let Some(item) = pull else {
            return self.show_outside_page(url, window, cx);
        };
        let folders: Vec<(ProjectId, PathBuf)> = self
            .projects
            .iter()
            .filter(|entry| !entry.scratch && !entry.meta.archived)
            .map(|entry| {
                (
                    entry.project.id.clone(),
                    PathBuf::from(&entry.project.root_path),
                )
            })
            .collect();
        cx.spawn_in(window, async move |this, cx| {
            let repo = item.repo.clone();
            let found = cx
                .background_spawn(async move {
                    folders.into_iter().find_map(|(project, folder)| {
                        let page = perihelion_git::page_repo(&folder).ok().flatten()?;
                        page.same(&repo).then_some(project)
                    })
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match found {
                    Some(project) => this.show_outside_pull(project, item, window, cx),
                    None => this.show_outside_page(url, window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_outside_pull(
        &mut self,
        project: ProjectId,
        item: ItemRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.open.as_ref().filter(|open| open.project.id == project);
        let last = open.map(|open| open.thread.id.clone()).or_else(|| {
            let entry = self.projects.iter().find(|e| e.project.id == project)?;
            let newest = entry
                .threads
                .iter()
                .max_by_key(|thread| thread.updated_at)?;
            Some(newest.id.clone())
        });
        match last {
            Some(thread) => {
                self.open_thread_inner(&thread, false, window, cx);
                self.show_pr(item, window, cx);
            }
            None => self.new_chat_then(project, window, cx, move |this, _, window, cx| {
                this.show_pr(item, window, cx)
            }),
        }
    }

    /// In the browser already on screen, else in a chat of no project with the
    /// browser over the whole window.
    fn show_outside_page(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let on_screen = self.panel == Panel::Chat && self.surface() == Some(Surface::Browser);
        if on_screen {
            return self.load_page(url, window, cx);
        }
        self.in_scratch_chat(window, cx, move |this, window, cx| {
            this.load_page(url, window, cx);
            if !this.right_panel_maximized() {
                this.toggle_panel_size(window, cx);
            }
        });
    }

    /// A web page opened with the app shows beside the open chat.
    fn show_page(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_some() {
            return self.load_page(url, window, cx);
        }
        // The browser belongs to a chat.
        self.in_scratch_chat(window, cx, move |this, window, cx| {
            this.load_page(url, window, cx)
        });
    }

    /// Does `then` in an empty chat without a project, made when there is none.
    pub(super) fn in_scratch_chat(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(project) = self.scratch_project() else {
            return;
        };
        match self.empty_idle_thread(&project) {
            Some(thread) => {
                self.open_thread_inner(&thread, false, window, cx);
                then(self, window, cx);
            }
            None => self.new_chat_then(project, window, cx, move |this, _, window, cx| {
                then(this, window, cx)
            }),
        }
    }

    fn load_page(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        self.browser_urls.insert(self.terminal_dir(), url);
        self.show_browser(window, cx);
        self.sync_browser(cx);
    }

    fn take_link_ask(
        &mut self,
        thread: &ThreadId,
        ask: LinkAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prompt) = ask.prompt {
            self.fill_linked_prompt(thread, prompt, window, cx);
        }
        self.take_link_wants(&ask.wants, cx);
    }

    /// Puts a linked prompt in the composer of `thread`, never over what is
    /// written there, and never sends it.
    fn fill_linked_prompt(
        &mut self,
        thread: &ThreadId,
        prompt: LinkedPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let LinkedPrompt { mut text, hidden } = prompt;
        // Sent by the user it would count as typed, and run.
        if starts_like_command(&text) {
            text = format!("Prompt from a link:\n{text}");
        }
        let draft = ComposerDraft {
            text,
            ..ComposerDraft::default()
        };
        // A chat with an unsent message keeps it, and this one waits beside it.
        let waits = !self.current_draft(cx).is_empty();
        self.recover_draft(thread, draft, window, cx);
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));
        let added = if waits {
            "This chat already has a draft. The linked prompt is kept beside it."
        } else {
            "Prompt added from a link. Read it before you send."
        };
        // The warning about a link stays until it is read.
        if hidden == 0 {
            self.notice = Some(added.into());
        } else {
            self.keep_line(
                super::toasts::Kind::Warning,
                format!(
                    "This prompt had hidden characters, it may be malicious. Perihelion removed \
                     {hidden} of them. {added}"
                ),
            );
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::Root;
    use gpui_kit::{TestAppContext, size};

    struct Fixture {
        owner: Entity<Workspace>,
        window: AnyWindowHandle,
        chat: ThreadId,
        folder: tempfile::TempDir,
        _data: tempfile::TempDir,
    }

    fn fixture(cx: &mut TestAppContext) -> Fixture {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "First", Isolation::ProjectRoot)
            .unwrap()
            .id;
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        cx.run_until_parked();
        Fixture {
            owner: owner.unwrap(),
            window: frame.into(),
            chat,
            folder,
            _data: data,
        }
    }

    fn follow(cx: &mut TestAppContext, fixture: &Fixture, link: &str) {
        cx.update_window(fixture.window, |_, window, app| {
            fixture
                .owner
                .update(app, |view, cx| view.open_deep_link(link, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// The composer's text and how many messages the open chat holds.
    fn composer(cx: &mut TestAppContext, fixture: &Fixture) -> (String, usize) {
        fixture.owner.read_with(cx, |view, app| {
            (
                view.composer.read(app).value().to_string(),
                view.open.as_ref().map_or(0, |open| open.items.len()),
            )
        })
    }

    #[gpui_kit::test]
    fn a_terminals_chat_with_options_is_checked_by_the_window(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        let start = |option: &str| AppCommand::ThreadStart {
            path: fixture.folder.path().into(),
            prompt: "hi".into(),
            title: None,
            provider: Some("perihelion-demo".into()),
            model: Some("demo-fast".into()),
            worktree: false,
            base: None,
            options: vec![(option.into(), "high".into())],
        };
        let mut run = |command| {
            cx.update_window(fixture.window, |_, window, app| {
                fixture
                    .owner
                    .update(app, |view, cx| view.run_window_command(command, window, cx))
            })
            .unwrap()
        };
        let refused = run(start("mode")).unwrap_err();
        assert!(refused.contains("can't be set"), "{refused}");
        assert!(run(start("thought_level")).unwrap()["id"].is_string());
    }

    #[gpui_kit::test]
    fn a_link_fills_the_composer_and_sends_nothing(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        follow(cx, &fixture, "perihelion://new?prompt=Fix%20the%20build");
        assert_eq!(composer(cx, &fixture), ("Fix the build".to_owned(), 0));

        // What is written stays.
        follow(
            cx,
            &fixture,
            &format!("perihelion://chat/{}?prompt=other", fixture.chat),
        );
        assert_eq!(composer(cx, &fixture), ("Fix the build".to_owned(), 0));
        // A command does not stay a command.
        follow(cx, &fixture, "perihelion://new?prompt=%2Fclear");
        let (text, sent) = composer(cx, &fixture);
        assert_eq!((text.as_str(), sent), ("Prompt from a link:\n/clear", 0));
    }

    #[gpui_kit::test]
    fn a_link_that_names_a_repository_opens_its_project(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        for args in [
            vec!["init", "-q"],
            vec![
                "remote",
                "add",
                "origin",
                "https://github.com/owner/name.git",
            ],
        ] {
            let ran = std::process::Command::new("git")
                .args(args)
                .current_dir(fixture.folder.path())
                .status()
                .unwrap();
            assert!(ran.success());
        }
        follow(cx, &fixture, "perihelion://new?prompt=Fix&repo=Owner/name");
        assert_eq!(composer(cx, &fixture), ("Fix".to_owned(), 0));
        // Another repository is asked about, and nothing is made or filled in.
        follow(
            cx,
            &fixture,
            "perihelion://new?prompt=other&repo=owner/else",
        );
        assert_eq!(composer(cx, &fixture), ("Fix".to_owned(), 0));
        cx.update_window(fixture.window, |_, window, app| {
            use gpui_kit::component::WindowExt as _;
            assert!(window.has_active_dialog(app));
        })
        .unwrap();
    }

    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn a_web_link_from_another_app_fills_the_window_with_the_browser(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        let open = |cx: &mut TestAppContext, url: &str| {
            cx.update_window(fixture.window, |_, window, app| {
                fixture.owner.update(app, |view, cx| {
                    view.open_outside_page(url.to_owned(), window, cx)
                });
            })
            .unwrap();
            cx.run_until_parked();
        };
        open(cx, "file:///etc/passwd");
        fixture.owner.read_with(cx, |view, _| {
            assert_eq!(view.surface(), None, "only web pages");
        });
        open(cx, "https://example.invalid/page");
        let chat = fixture.owner.read_with(cx, |view, _| {
            assert_eq!(view.surface(), Some(Surface::Browser));
            assert!(view.right_panel_maximized());
            let open = view.open.as_ref().unwrap();
            assert!(open.items.is_empty());
            assert_eq!(
                view.browser_urls
                    .get(&view.terminal_dir())
                    .map(String::as_str),
                Some("https://example.invalid/page")
            );
            open.thread.id.clone()
        });
        // The next one goes to the browser on screen.
        open(cx, "https://example.invalid/next");
        fixture.owner.read_with(cx, |view, _| {
            assert_eq!(view.open.as_ref().unwrap().thread.id, chat);
            assert_eq!(
                view.browser_urls
                    .get(&view.terminal_dir())
                    .map(String::as_str),
                Some("https://example.invalid/next")
            );
        });
    }

    /// The app was started by the page itself, so no chat is open yet.
    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn a_page_that_starts_the_app_is_shown(cx: &mut TestAppContext) {
        for with_project in [false, true] {
            let data = tempfile::tempdir().unwrap();
            let folder = tempfile::tempdir().unwrap();
            let engine = Engine::in_memory(data.path()).unwrap();
            if with_project {
                engine.add_project(folder.path()).unwrap();
            }
            cx.update(|app| {
                gpui_kit::init(app);
                super::super::init(app);
                opening_window(app);
                assert!(!receive(Incoming::Page("file:///a.html".into()), app));
            });
            cx.run_until_parked();
            let mut owner = None;
            let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
                let entity =
                    app.new(|cx| Workspace::at_home(engine, data.path().into(), window, cx));
                owner = Some(entity.clone());
                Root::new(entity, window, app)
            });
            let owner = owner.unwrap();
            cx.update(|app| take_incoming(frame.into(), &owner, app));
            cx.run_until_parked();
            owner.read_with(cx, |view, _| {
                assert!(view.open.is_some(), "with a project: {with_project}");
                assert_eq!(view.surface(), Some(Surface::Browser));
                let page = view.browser_urls.get(&view.terminal_dir());
                assert_eq!(page.map(String::as_str), Some("file:///a.html"));
            });
            // The next round starts without a window again.
            drop(owner);
            frame
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
            cx.run_until_parked();
        }
    }

    #[gpui_kit::test]
    fn a_link_to_an_unknown_folder_adds_nothing_by_itself(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        let other = fixture.folder.path().join("inner");
        std::fs::create_dir(&other).unwrap();
        follow(
            cx,
            &fixture,
            &format!("perihelion://project?path={}", other.display()),
        );
        fixture.owner.read_with(cx, |view, _| {
            assert_eq!(view.projects.len(), 1);
            assert!(view.asking_to_add.upgrade().is_some());
        });
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_link_to_a_folder_whose_name_misleads_is_refused(cx: &mut TestAppContext) {
        let fixture = fixture(cx);
        let real = fixture.folder.path().join("in\u{202e}ner");
        let clean = fixture.folder.path().join("clean");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &clean).unwrap();
        let url = format!("perihelion://project?path={}", clean.display());
        follow(cx, &fixture, &url);
        fixture.owner.read_with(cx, |view, _| {
            assert!(view.asking_to_add.upgrade().is_none());
            let notice = view.notice.clone().unwrap_or_default();
            assert!(notice.contains("There is no folder"), "{notice}");
        });
    }

    #[gpui_kit::test]
    fn what_comes_without_a_window_asks_for_one(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let page = |name: &str| Incoming::Page(format!("file:///{name}.html"));
            assert!(receive(page("a"), cx));
            opening_window(cx);
            assert!(!receive(Incoming::Link("perihelion://new".into()), cx));
            assert!(!receive(page("b"), cx));
            let pending = &cx.global::<Inbox>().pending;
            assert!(matches!(
                pending.as_slice(),
                [Incoming::Link(_), Incoming::Page(page)] if page == "file:///b.html"
            ));
            opening_failed(cx);
            assert!(receive(page("c"), cx));
        });
    }
}
