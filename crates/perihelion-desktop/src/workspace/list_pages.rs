//! The "Pull requests" and "Issues" pages in the window: opening them, and doing what they
//! ask in the project each row names, never in the open chat's.

use std::path::{Path, PathBuf};

use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement as _, Subscription, Window,
};
use perihelion_core::ProjectId;
use perihelion_engine::{Engine, PageSource};

use super::util::project_order;
use super::{Panel, ProjectKey, UNTITLED, Workspace};
use crate::pr_view::{ListPage, PageEvent, PageKind};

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

type Page = Option<(Entity<ListPage>, Subscription)>;

/// Each page is made at its first visit and kept, so the next one shows what was read.
#[derive(Default)]
pub(super) struct ListPages {
    prs: Page,
    issues: Page,
}

impl ListPages {
    fn of(&self, kind: PageKind) -> &Page {
        match kind {
            PageKind::PullRequests => &self.prs,
            PageKind::Issues => &self.issues,
        }
    }

    pub(super) fn views(&self) -> impl Iterator<Item = &Entity<ListPage>> {
        self.prs.iter().chain(&self.issues).map(|(view, _)| view)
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
            Some((view, _)) => view.clone(),
            None => {
                let engine = self.engine.clone();
                let view = cx.new(|cx| ListPage::new(engine, kind, window, cx));
                let events = cx.subscribe_in(&view, window, Self::page_event);
                let held = Some((view.clone(), events));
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
            Some((view, _)) => view.clone().into_any_element(),
            None => self.render_welcome(cx),
        }
    }

    /// A page that was left reads no further.
    pub(super) fn stop_hidden_pages(&mut self, cx: &mut Context<Self>) {
        for kind in [PageKind::PullRequests, PageKind::Issues] {
            if self.page() != panel_of(kind)
                && let Some((view, _)) = self.list_pages.of(kind)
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
            PageEvent::Close => self.leave_list_page(window, cx),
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
