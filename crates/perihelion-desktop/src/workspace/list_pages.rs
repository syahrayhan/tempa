//! The "Pull requests" and "Issues" pages in the window: opening them, and doing what they
//! ask in the project each row names, never in the open chat's.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement as _, Pixels, Subscription, Window,
};
use perihelion_core::{ProjectId, ThreadId};
use perihelion_engine::{Engine, PageSource};

use super::util::project_order;
use super::{Panel, ProjectKey, UNTITLED, Workspace};
use crate::pr_view::{ListPage, PageEvent, PageKind, PanelState};
use crate::theme;

/// Puts `sources` in the sidebar's order of their projects, each project's folders as they
/// were. Blocking.
pub(crate) fn sidebar_order(engine: &Engine, sources: &mut [PageSource]) {
    let projects = engine.projects().unwrap_or_default();
    let keys: Vec<ProjectKey> = projects
        .iter()
        .map(|project| ProjectKey {
            name: project.name.to_lowercase(),
            created_at: project.created_at,
            last_used: engine
                .threads(&project.id)
                .unwrap_or_default()
                .iter()
                .map(|thread| thread.updated_at)
                .max()
                .unwrap_or(project.created_at),
            meta: engine.project_meta(&project.id).unwrap_or_default(),
        })
        .collect();
    let chosen = engine.settings().unwrap_or_default().project_order;
    let order: Vec<&ProjectId> = project_order(&keys, chosen)
        .into_iter()
        .map(|ix| &projects[ix].id)
        .collect();
    sources.sort_by_key(|source| order.iter().position(|id| **id == source.project));
}

/// How a page's panel stands is read here, where the page itself cannot be.
type Page = (Entity<ListPage>, Rc<Cell<PanelState>>, Subscription);

/// Each page is made at its first visit and kept, so the next one shows what was read.
#[derive(Default)]
pub(super) struct ListPages {
    prs: Option<Page>,
    issues: Option<Page>,
    /// The dock was last drawn beside a page, not beside a chat.
    dock_of_page: bool,
    /// The width it last had beside a chat, and beside a page.
    dock_w: [Option<Pixels>; 2],
    /// The chat whose own width the dock has, and the width each chat left, unless
    /// one width is shared. Kept until the app closes, as the others are.
    dock_chat: Option<ThreadId>,
    chat_w: HashMap<ThreadId, Pixels>,
}

impl ListPages {
    fn of(&self, kind: PageKind) -> &Option<Page> {
        match kind {
            PageKind::PullRequests => &self.prs,
            PageKind::Issues => &self.issues,
        }
    }

    pub(super) fn views(&self) -> impl Iterator<Item = &Entity<ListPage>> {
        self.prs.iter().chain(&self.issues).map(|(view, ..)| view)
    }
}

fn panel_of(kind: PageKind) -> Panel {
    match kind {
        PageKind::PullRequests => Panel::Prs,
        PageKind::Issues => Panel::Issues,
    }
}

impl Workspace {
    /// Opens the page, or goes back to the chat when it is the one on screen.
    pub(super) fn toggle_list_page(
        &mut self,
        kind: PageKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel == panel_of(kind) {
            self.leave_list_page(window, cx);
        } else {
            self.show_list_page(kind, window, cx);
        }
    }

    /// Goes back to the chat.
    pub(super) fn leave_list_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel = Panel::Chat;
        self.ensure_surface(window, cx);
        self.focus_content(window, cx);
        cx.notify();
    }

    /// Puts the page on screen and reads its list again.
    pub(super) fn show_list_page(
        &mut self,
        kind: PageKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ListPage> {
        let view = match self.list_pages.of(kind) {
            Some((view, ..)) => view.clone(),
            None => {
                let engine = self.engine.clone();
                let view = cx.new(|cx| ListPage::new(engine, kind, window, cx));
                let events = cx.subscribe_in(&view, window, Self::page_event);
                let held = Some((view.clone(), view.read(cx).panel.clone(), events));
                match kind {
                    PageKind::PullRequests => self.list_pages.prs = held,
                    PageKind::Issues => self.list_pages.issues = held,
                }
                view
            }
        };
        if self.panel != panel_of(kind) {
            self.panel = panel_of(kind);
            view.update(cx, |page, cx| page.reload(cx));
            self.ensure_surface(window, cx);
        }
        cx.notify();
        view
    }

    pub(super) fn render_list_page(
        &mut self,
        kind: PageKind,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match self.list_pages.of(kind) {
            Some((view, ..)) => view.clone().into_any_element(),
            None => self.render_welcome(cx),
        }
    }

    fn page_on_screen(&self) -> Option<&Page> {
        let kind = match self.page() {
            Panel::Prs => PageKind::PullRequests,
            Panel::Issues => PageKind::Issues,
            _ => return None,
        };
        self.list_pages.of(kind).as_ref()
    }

    /// The page on screen, which has a panel of its own in place of the chat's.
    pub(super) fn shown_page(&self) -> Option<&Entity<ListPage>> {
        self.page_on_screen().map(|(view, ..)| view)
    }

    /// How the panel of the page on screen stands.
    pub(super) fn page_panel(&self) -> Option<PanelState> {
        self.page_on_screen().map(|(_, panel, _)| panel.get())
    }

    /// The width the dock starts with, and the one it goes back to: a page's panel has its
    /// own, at first half the window as in T3 Code.
    pub(super) fn place_dock(
        &mut self,
        shown: bool,
        widest: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Pixels {
        let of_page = self.page_panel().is_some();
        let first = match of_page {
            true => window.viewport_size().width * 0.5,
            false => theme::layout::right_dock_w(),
        };
        let now = self.columns.read(cx).sizes().get(2).copied();
        let shared = self.settings.shared_panel_width;
        let chat = self
            .open
            .as_ref()
            .filter(|_| !of_page && !shared)
            .map(|open| open.thread.id.clone());
        let pages = &mut self.list_pages;
        // A hidden dock has no width, and takes none either.
        if let Some(width) = now.filter(|width| *width > Pixels::ZERO) {
            pages.dock_w[usize::from(pages.dock_of_page)] = Some(width);
            if let Some(chat) = &pages.dock_chat
                && !pages.dock_of_page
            {
                pages.chat_w.insert(chat.clone(), width);
            }
        }
        if shown && (pages.dock_of_page != of_page || pages.dock_chat != chat) {
            pages.dock_of_page = of_page;
            pages.dock_chat.clone_from(&chat);
            if now.is_some() {
                let back = match &chat {
                    Some(chat) => pages.chat_w.get(chat).copied(),
                    None => pages.dock_w[usize::from(of_page)],
                };
                let width = back.unwrap_or(first).min(widest);
                cx.defer_in(window, move |this, window, cx| {
                    this.columns
                        .update(cx, |columns, cx| columns.resize_panel(2, width, window, cx));
                });
            }
        }
        first.min(widest)
    }

    /// A page that was left reads no further.
    pub(super) fn stop_hidden_pages(&mut self, cx: &mut Context<Self>) {
        for kind in [PageKind::PullRequests, PageKind::Issues] {
            if self.page() != panel_of(kind)
                && let Some((view, ..)) = self.list_pages.of(kind)
            {
                view.update(cx, |page, _| page.stop());
            }
        }
    }

    /// The open chat's project, as a page names it.
    pub(super) fn open_source(&self) -> Option<PageSource> {
        let open = self.open.as_ref()?;
        Some(PageSource {
            project: open.project.id.clone(),
            project_name: open.project.name.clone(),
            folder: open.workdir.clone(),
        })
    }

    fn page_event(
        &mut self,
        page: &Entity<ListPage>,
        event: &PageEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.clone() {
            PageEvent::CheckedOut(folder) => {
                if self.open_works_in(&folder) {
                    self.reload_open_thread();
                }
                self.refresh_side_data(cx);
            }
            PageEvent::AddToChat {
                project,
                folder,
                text,
            } => self.add_to_chat_of(project, folder, text, window, cx),
            PageEvent::StartFromIssue { project, issue } => {
                let engine = self.engine.clone();
                self.start_with_prompt(
                    move || engine.start_issue_thread(&project, &issue),
                    window,
                    cx,
                );
            }
            PageEvent::StartFromTrackerIssue {
                project,
                account,
                key,
            } => {
                let engine = self.engine.clone();
                self.start_with_prompt(
                    move || engine.start_tracker_thread(&project, &account, &key),
                    window,
                    cx,
                );
            }
            PageEvent::LinkToThread {
                project,
                url,
                title,
            } => {
                let chat = self
                    .open
                    .as_ref()
                    .filter(|open| open.project.id == project)
                    .map(|open| open.thread.id.clone());
                match chat {
                    Some(chat) => self.link_item(chat, url, title, cx),
                    None => page.update(cx, |page, cx| {
                        page.say("Open a chat of this item's project to link it.", cx)
                    }),
                }
            }
            PageEvent::Changed => self.refresh_side_data(cx),
        }
        cx.notify();
    }

    fn open_works_in(&self, folder: &Path) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.workdir == folder)
    }

    /// Puts `text` in the composer of a chat of `project`: the open one when it works in
    /// `folder`, else one with nothing in it yet. Nothing is sent.
    fn add_to_chat_of(
        &mut self,
        project: ProjectId,
        folder: PathBuf,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_works_in(&folder) {
            self.panel = Panel::Chat;
            self.ensure_surface(window, cx);
            return self.add_to_composer(&text, window, cx);
        }
        if let Some(thread) = self.empty_idle_thread(&project) {
            self.open_thread(&thread, window, cx);
            return self.add_to_composer(&text, window, cx);
        }
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let made = cx
                .background_spawn(async move {
                    let isolation = engine.default_isolation(&project);
                    let thread = engine
                        .create_unstarted_thread(&project, UNTITLED, isolation, false, None)?;
                    if let Err(error) = engine.snapshot_new_chat_project_default(&thread) {
                        log::warn!("couldn't keep the project's model for the chat: {error}");
                    }
                    Ok::<_, perihelion_engine::Error>(thread)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reload_projects();
                match made {
                    Ok(thread) => {
                        this.open_thread(&thread.id, window, cx);
                        this.add_to_composer(&text, window, cx);
                    }
                    Err(error) => this.fail("Couldn't create the chat", error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AnyWindowHandle, TestAppContext, px, test::TestWindowExt as _};

    use super::*;
    use crate::workspace::{Surface, shortcuts::tests::window_with_chats};

    fn draw(window: AnyWindowHandle, cx: &mut TestAppContext) {
        for _ in 0..2 {
            cx.update_window(window, |_, window, app| window.render_frame(app))
                .unwrap();
            cx.run_until_parked();
        }
    }

    fn act(
        owner: &Entity<Workspace>,
        window: AnyWindowHandle,
        cx: &mut TestAppContext,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
    ) {
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| act(this, window, cx));
        })
        .unwrap();
        draw(window, cx);
    }

    #[gpui_kit::test]
    fn the_copy_keys_are_about_the_pull_request_beside_the_list(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        act(&owner, window, cx, |this, window, cx| {
            this.show_list_page(PageKind::PullRequests, window, cx);
        });
        act(&owner, window, cx, |this, window, cx| {
            let (page, source) = (this.shown_page().unwrap().clone(), this.open_source());
            let repo = perihelion_git::RepoId::from_pr_url("https://github.com/o/r/pull/5");
            page.update(cx, |page, cx| {
                page.show_pull_request_of(source.unwrap(), repo.unwrap(), 5, window, cx);
            });
        });
        for (number, expected) in [(true, "#5"), (false, "https://github.com/o/r/pull/5")] {
            act(&owner, window, cx, move |this, _, cx| {
                assert!(this.copy_reference(number, cx));
                assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), expected);
            });
        }
    }

    #[gpui_kit::test]
    fn a_page_has_a_panel_of_its_own_in_the_right_column(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        act(&owner, window, cx, |this, window, cx| {
            this.open_surface(Surface::Files, window, cx);
            this.show_list_page(PageKind::Issues, window, cx);
        });
        let dock = |cx: &mut TestAppContext| {
            let mut width = None;
            cx.update_window(window, |_, window, _| {
                width = window
                    .try_find("right-panel")
                    .map(|panel| panel.bounds().size.width);
            })
            .unwrap();
            width
        };
        // The chat's panel stays with the chat, and there is nothing to show here yet.
        assert_eq!(dock(cx), None);
        cx.update_window(window, |_, window, app| {
            assert!(window.try_find("toggle-terminal").is_none());
            window.click("toggle-right-panel", app);
            assert!(!owner.read(app).right_panel_shown());
        })
        .unwrap();
        act(&owner, window, cx, |this, window, cx| {
            let (page, source) = (this.shown_page().unwrap().clone(), this.open_source());
            page.update(cx, |page, cx| {
                let issue = crate::pr_view::IssueKey::Tracker("a".into(), "ENG-1".into());
                page.show_issue_of(source.unwrap(), issue, window, cx);
            });
        });
        assert_eq!(dock(cx), Some(px(600.)), "half the window");
        act(&owner, window, cx, |this, window, cx| {
            this.toggle_terminal(window, cx);
            assert!(!this.terminal_open);
            this.toggle_panel_size(window, cx);
            assert!(this.right_panel_maximized());
            this.toggle_panel_size(window, cx);
            this.leave_list_page(window, cx);
        });
        let chat = owner.read_with(cx, |this, _| this.surface());
        assert_eq!(chat, Some(Surface::Files));
        assert_eq!(dock(cx), Some(theme::layout::right_dock_w()));
        // Its key closes the page's tab, not the chat's.
        act(&owner, window, cx, |this, window, cx| {
            this.show_list_page(PageKind::Issues, window, cx);
            assert!(this.right_panel_shown());
            this.close_tab(window, cx);
            assert!(!this.right_panel_shown());
            this.leave_list_page(window, cx);
            assert_eq!(this.surface(), Some(Surface::Files));
        });
    }

    #[gpui_kit::test]
    fn each_chat_keeps_its_panel_width_unless_one_is_shared(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let width = |cx: &mut TestAppContext| {
            owner.read_with(cx, |this, cx| this.columns.read(cx).sizes()[2])
        };
        let resize = |width: f32| {
            move |this: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
                this.columns.update(cx, |columns, cx| {
                    columns.resize_panel(2, px(width), window, cx)
                });
            }
        };
        let show = |id: ThreadId| {
            move |this: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
                this.open_thread(&id, window, cx);
                this.open_surface(Surface::Files, window, cx);
            }
        };
        act(&owner, window, cx, show(ids[0].clone()));
        act(&owner, window, cx, resize(450.));
        act(&owner, window, cx, show(ids[1].clone()));
        assert_eq!(width(cx), theme::layout::right_dock_w());
        act(&owner, window, cx, resize(500.));
        act(&owner, window, cx, show(ids[0].clone()));
        assert_eq!(width(cx), px(450.));
        act(&owner, window, cx, |this, _, cx| {
            this.settings.shared_panel_width = true;
            cx.notify();
        });
        act(&owner, window, cx, show(ids[1].clone()));
        assert_eq!(width(cx), px(450.));
    }

    #[gpui_kit::test]
    fn chats_and_pages_keep_their_own_panel_width_while_it_is_hidden(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        let resize = |width: f32| {
            move |this: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
                this.columns.update(cx, |columns, cx| {
                    columns.resize_panel(2, px(width), window, cx)
                });
            }
        };
        let width = |cx: &mut TestAppContext| {
            owner.read_with(cx, |this, cx| this.columns.read(cx).sizes()[2])
        };
        let close = |this: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
            this.toggle_right_panel(window, cx);
            assert!(!this.right_panel_shown());
        };
        act(&owner, window, cx, |this, window, cx| {
            this.open_surface(Surface::Files, window, cx)
        });
        act(&owner, window, cx, resize(450.));
        assert_eq!(width(cx), px(450.));
        // From a chat whose panel is closed to a page that opens its own, and back.
        act(&owner, window, cx, close);
        assert_eq!(width(cx), px(0.));
        act(&owner, window, cx, |this, window, cx| {
            this.show_list_page(PageKind::Issues, window, cx);
        });
        act(&owner, window, cx, |this, window, cx| {
            let (page, source) = (this.shown_page().unwrap().clone(), this.open_source());
            page.update(cx, |page, cx| {
                let issue = crate::pr_view::IssueKey::Tracker("a".into(), "ENG-1".into());
                page.show_issue_of(source.unwrap(), issue, window, cx);
            });
        });
        assert_eq!(width(cx), px(600.), "half the window");
        act(&owner, window, cx, resize(500.));
        act(&owner, window, cx, |this, window, cx| {
            this.leave_list_page(window, cx)
        });
        assert_eq!(width(cx), px(0.));
        act(&owner, window, cx, |this, window, cx| {
            this.toggle_right_panel(window, cx);
        });
        assert_eq!(width(cx), px(450.));
        // The page's closed one comes back at its own width too.
        act(&owner, window, cx, |this, window, cx| {
            this.show_list_page(PageKind::Issues, window, cx);
            this.toggle_right_panel(window, cx);
        });
        assert_eq!(width(cx), px(0.));
        act(&owner, window, cx, |this, window, cx| {
            this.toggle_right_panel(window, cx);
        });
        assert_eq!(width(cx), px(500.));
    }
}
