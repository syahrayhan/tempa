//! What was opened from a list, beside it: a tab for each pull request or issue, as in T3
//! Code. The workspace puts it in the window's right column.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, button::ButtonVariants as _, h_flex,
};
use gpui_kit::{
    AnyElement, App, Context, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_core::ProjectId;
use perihelion_engine::PageSource;
use perihelion_git::{PrState, RepoId};

use super::issues::IssueSource;
use super::{IssueKey, ListPage, key};
use crate::motion::Button;
use crate::pr_view::PrTarget;
use crate::pr_view::header::state_look;
use crate::theme;
use crate::workspace::scrolls_sideways;

/// How the panel stands, for the workspace that draws it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PanelState {
    /// Something is open in it, shown or not.
    pub any: bool,
    pub shown: bool,
    pub maximized: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Opened {
    PullRequest(RepoId, u64),
    Issue(IssueKey),
    NewIssue(ProjectId),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Tab {
    source: PageSource,
    of: Opened,
}

impl Tab {
    fn id(&self) -> String {
        match &self.of {
            Opened::PullRequest(repo, number) => format!("{}#{number}", key(repo)),
            Opened::Issue(IssueKey::Repository(repo, number)) => format!("{}#{number}", key(repo)),
            Opened::Issue(IssueKey::Tracker(account, issue)) => format!("{account}:{issue}"),
            Opened::NewIssue(project) => format!("new:{}", project.as_str()),
        }
    }

    /// The repository it is in; a tracker's issue is in none.
    pub(super) fn repository(&self) -> Option<&RepoId> {
        match &self.of {
            Opened::PullRequest(repo, _) | Opened::Issue(IssueKey::Repository(repo, _)) => {
                Some(repo)
            }
            Opened::Issue(IssueKey::Tracker(..)) | Opened::NewIssue(_) => None,
        }
    }

    fn title(&self) -> SharedString {
        match &self.of {
            Opened::PullRequest(_, number) | Opened::Issue(IssueKey::Repository(_, number)) => {
                format!("#{number}").into()
            }
            Opened::Issue(IssueKey::Tracker(_, key)) => key.clone().into(),
            Opened::NewIssue(_) => "New issue".into(),
        }
    }
}

impl ListPage {
    pub(super) fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active?)
    }

    /// The one on screen beside the list.
    fn shown_tab(&self) -> Option<&Opened> {
        let tab = self.active_tab().filter(|_| self.panel.get().shown)?;
        Some(&tab.of)
    }

    #[cfg(test)]
    pub(crate) fn show_pull_request_of(
        &mut self,
        source: PageSource,
        repo: RepoId,
        number: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_tab(source, Opened::PullRequest(repo, number), window, cx);
    }

    /// The number and address of the pull request beside the list.
    pub(crate) fn shown_pull_request(&self) -> Option<(u64, String)> {
        match self.shown_tab()? {
            Opened::PullRequest(repo, number) => {
                Some((*number, perihelion_git::ItemRef::url(repo, *number, false)))
            }
            _ => None,
        }
    }

    pub(super) fn shows_pr(&self, repo: &RepoId, number: u64) -> bool {
        matches!(self.shown_tab(), Some(Opened::PullRequest(of, shown))
            if *shown == number && of == repo)
    }

    pub(super) fn shows_issue(&self, issue: &IssueKey) -> bool {
        matches!(self.shown_tab(), Some(Opened::Issue(shown)) if shown == issue)
    }

    /// Puts `of` in a tab of its own, or in the one it has, and shows it.
    pub(super) fn open_tab(
        &mut self,
        source: PageSource,
        of: Opened,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = match self.tabs.iter().position(|tab| tab.of == of) {
            Some(at) => {
                self.tabs[at].source = source;
                at
            }
            None => {
                self.tabs.push(Tab { source, of });
                self.tabs.len() - 1
            }
        };
        self.set_panel(cx, |panel| panel.shown = true);
        self.activate(at, window, cx);
    }

    fn activate(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(at).cloned() else {
            return;
        };
        self.active = Some(at);
        self.strip.scroll_to_item(at);
        let project = tab.source.project.clone();
        self.column(&tab.source, window, cx)
            .update(cx, |view, cx| match tab.of {
                Opened::PullRequest(repo, number) => view.show_of(Some(repo), number, cx),
                Opened::Issue(IssueKey::Repository(repo, number)) => {
                    view.show_issue(Some(repo), number, window, cx);
                }
                Opened::Issue(IssueKey::Tracker(account, key)) => {
                    view.set_project(project);
                    view.show_tracker_issue(account, key, window, cx);
                }
                Opened::NewIssue(project) => {
                    view.set_project(project);
                    view.open_new_issue(window, cx);
                }
            });
        cx.notify();
    }

    fn set_panel(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut PanelState)) {
        let mut panel = self.panel.get();
        change(&mut panel);
        panel.any = !self.tabs.is_empty();
        panel.shown &= panel.any;
        panel.maximized &= panel.shown;
        self.panel.set(panel);
        cx.notify();
    }

    pub(crate) fn show_panel(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.set_panel(cx, |panel| panel.shown = shown);
    }

    pub(crate) fn toggle_panel_size(&mut self, cx: &mut Context<Self>) {
        // From a closed panel, straight to the whole width.
        self.set_panel(cx, |panel| {
            panel.maximized = !panel.maximized;
            panel.shown = true;
        });
    }

    pub(crate) fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.active {
            self.close_tab(at, window, cx);
        }
    }

    fn close_tab(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        if at >= self.tabs.len() {
            return;
        }
        self.tabs.remove(at);
        let active = self.active.unwrap_or_default();
        let next = if at < active { active - 1 } else { active };
        let next = next.min(self.tabs.len().saturating_sub(1));
        self.active = (!self.tabs.is_empty()).then_some(next);
        self.set_panel(cx, |_| {});
        if self.active.is_some() && at == active {
            self.activate(next, window, cx);
        }
    }

    /// The new issue of `source` was filed: its tab names it from now on.
    pub(super) fn filed(&mut self, source: &PageSource, issue: IssueKey, cx: &mut Context<Self>) {
        let form = |tab: &&mut Tab| tab.source == *source && matches!(tab.of, Opened::NewIssue(_));
        if let Some(tab) = self.tabs.iter_mut().find(form) {
            tab.of = Opened::Issue(issue);
        }
        cx.notify();
    }

    /// Links inside a pull request lead to others in the same view; the tab goes with them,
    /// in place of one that already named the same.
    pub(super) fn follow_view(&mut self, cx: &App) {
        let (Some(at), Some(detail)) = (self.active, &self.detail) else {
            return;
        };
        let view = detail.view.read(cx);
        let Some(tab) = self
            .tabs
            .get_mut(at)
            .filter(|tab| tab.source == detail.source)
        else {
            return;
        };
        if let (Opened::PullRequest(repo, number), PrTarget::Number(now)) =
            (&mut tab.of, view.target)
            && *number != now
        {
            *number = now;
            if let Some(of) = &view.repository {
                *repo = of.clone();
            }
            let now = tab.of.clone();
            let twin = |(ix, tab): (usize, &Tab)| ix != at && tab.of == now;
            if let Some(twin) = self.tabs.iter().enumerate().position(twin) {
                self.tabs.remove(twin);
                self.active = Some(if twin < at { at - 1 } else { at });
            }
        }
    }

    fn tab_look(&self, tab: &Tab, cx: &App) -> (IconName, Hsla) {
        let muted = cx.theme().muted_foreground;
        match &tab.of {
            Opened::PullRequest(repo, number) => {
                let state = self.prs.iter().find(|entry| entry.is(repo, *number));
                let state = state.map(|entry| {
                    let info = &entry.row.info;
                    match info.state.as_str() {
                        "MERGED" => PrState::Merged,
                        "CLOSED" => PrState::Closed,
                        _ if info.is_draft => PrState::Draft,
                        _ => PrState::Open,
                    }
                });
                match state {
                    Some(state) => {
                        let (icon, tone, _) = state_look(state, cx);
                        (icon, tone)
                    }
                    None => (IconName::GitPullRequest, muted),
                }
            }
            Opened::Issue(issue) => {
                let entry = self.issues.iter().find(|entry| entry.key() == *issue);
                match entry.map(|entry| match &entry.of {
                    IssueSource::Repository(_, issue) => issue.closed,
                    IssueSource::Tracker(issue) => issue.closed,
                }) {
                    Some(true) => (IconName::CircleCheck, cx.theme().magenta),
                    Some(false) => (IconName::CircleDot, theme::palette(cx).added),
                    None => (IconName::CircleDot, muted),
                }
            }
            Opened::NewIssue(_) => (IconName::Plus, muted),
        }
    }

    /// The tabs, for the panel's header.
    pub(crate) fn render_tabs(&mut self, cx: &mut Context<Self>) -> AnyElement {
        // Not when the list is drawn: a panel over the whole width leaves it out.
        self.follow_view(cx);
        let tabs: Vec<AnyElement> = (0..self.tabs.len())
            .map(|at| self.render_tab(at, cx))
            .collect();
        h_flex()
            .id("page-tabs")
            .role(gpui_kit::Role::TabList)
            .aria_label("Panel tabs")
            .flex_1()
            .min_w_0()
            .gap_1()
            .overflow_x_scroll()
            .on_scroll(scrolls_sideways)
            .track_scroll(&self.strip)
            .children(tabs)
            .into_any_element()
    }

    fn render_tab(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let tab = &self.tabs[at];
        let theme = cx.theme();
        let (id, title) = (tab.id(), tab.title());
        let active = self.active == Some(at);
        let (icon, tone) = self.tab_look(tab, cx);
        let hover = SharedString::from(format!("page-tab-group-{id}"));
        let (accent, foreground, ring) = (theme.accent, theme.foreground, theme.ring);
        h_flex()
            .id(SharedString::from(format!("page-tab-{id}")))
            .group(hover.clone())
            .role(gpui_kit::Role::Tab)
            .aria_label(title.clone())
            .aria_selected(active)
            .focusable()
            .tab_stop(true)
            .flex_none()
            .h(px(24.))
            .max_w(px(144.))
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .focus_visible(move |style| style.border_color(ring))
            .pl(px(5.))
            .pr(px(7.))
            .gap_1()
            .rounded(px(6.))
            .text_xs()
            .cursor_pointer()
            .map(|this| match active {
                true => this.bg(accent).text_color(foreground),
                false => this
                    .text_color(theme.muted_foreground)
                    .hover(move |style| style.bg(accent.opacity(0.6)).text_color(foreground)),
            })
            .child(
                div()
                    .relative()
                    .flex_none()
                    .size(px(16.))
                    .child(
                        h_flex()
                            .size_full()
                            .justify_center()
                            .group_hover(hover.clone(), |style| style.invisible())
                            .child(Icon::new(icon).size(px(12.)).text_color(tone)),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .invisible()
                            .group_hover(hover, |style| style.visible())
                            .child(
                                Button::new(SharedString::from(format!("page-tab-close-{id}")))
                                    .ghost()
                                    .xsmall()
                                    .size(px(16.))
                                    .icon(Icon::new(IconName::X).size(px(12.)))
                                    .accessibility_label(format!("Close {title}"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.close_tab(at, window, cx)
                                    })),
                            ),
                    ),
            )
            .child(div().min_w_0().truncate().child(title))
            // Else the title bar behind takes a drag or a double click as its own.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.activate(at, window, cx)
            }))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| this.close_tab(at, window, cx)),
            )
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "delete" | "backspace" => this.close_tab(at, window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .into_any_element()
    }

    /// The pull request or issue of the tab on show.
    pub(crate) fn render_detail(&self) -> AnyElement {
        match (&self.detail, self.active_tab()) {
            (Some(detail), Some(tab)) if detail.source == tab.source => {
                detail.view.clone().into_any_element()
            }
            _ => div().into_any_element(),
        }
    }
}
