//! The bar above a list: its search, T3 Code's filters and sorts, and the saved views of them.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Side, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, Context, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, SharedString, Styled as _, WeakEntity, Window, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_engine::{
    ChecksFilter, DraftFilter, PrInvolvement, PrListFilter, PrListSort, PrListState, ReviewFilter,
    SavedIssueView, SavedPrView,
};

use super::{ListPage, PageKind};
use crate::motion::Button;

/// Below this list width the search has a line of its own.
pub(super) const SEARCH_ALONE_W: Pixels = px(512.);
/// The search once it stands in the header.
const HEADER_SEARCH_W: Pixels = px(224.);

/// What a menu of one choice offers: its words, icon and value.
pub(super) type Choice<T> = (&'static str, IconName, T);
type Offer<T> = (SharedString, IconName, T);

const STATES: [Choice<PrListState>; 4] = [
    ("All", IconName::Layers, PrListState::All),
    ("Open", IconName::GitPullRequest, PrListState::Open),
    (
        "Closed",
        IconName::GitPullRequestClosed,
        PrListState::Closed,
    ),
    ("Merged", IconName::GitMerge, PrListState::Merged),
];

const INVOLVEMENT: [Choice<PrInvolvement>; 3] = [
    ("All", IconName::Layers, PrInvolvement::All),
    ("Reviewing", IconName::Eye, PrInvolvement::Reviewing),
    ("Authored", IconName::PenLine, PrInvolvement::Authored),
];

pub(super) const SORTS: [Choice<PrListSort>; 7] = [
    ("Merge readiness", IconName::ListChecks, PrListSort::Ready),
    ("Blocked on me", IconName::UserLock, PrListSort::Blocked),
    ("Recently updated", IconName::Clock, PrListSort::Updated),
    (
        "Newest shown",
        IconName::CalendarArrowDown,
        PrListSort::Newest,
    ),
    (
        "Oldest shown",
        IconName::CalendarArrowUp,
        PrListSort::Oldest,
    ),
    ("Largest shown", IconName::Maximize2, PrListSort::Largest),
    ("Smallest shown", IconName::Minimize2, PrListSort::Smallest),
];

const DRAFTS: [Choice<Option<DraftFilter>>; 3] = [
    ("All", IconName::Layers, None),
    (
        "Drafts only",
        IconName::GitPullRequestDraft,
        Some(DraftFilter::Only),
    ),
    ("Hide drafts", IconName::EyeOff, Some(DraftFilter::Hide)),
];

const REVIEWS: [Choice<Option<ReviewFilter>>; 5] = [
    ("All", IconName::Layers, None),
    (
        "Approved",
        IconName::CircleCheck,
        Some(ReviewFilter::Approved),
    ),
    (
        "Changes requested",
        IconName::CircleX,
        Some(ReviewFilter::ChangesRequested),
    ),
    (
        "Review required",
        IconName::CircleDashed,
        Some(ReviewFilter::ReviewRequired),
    ),
    (
        "No reviews",
        IconName::CircleSlash,
        Some(ReviewFilter::None),
    ),
];

const CHECKS: [Choice<Option<ChecksFilter>>; 3] = [
    ("All", IconName::Layers, None),
    (
        "Passing",
        IconName::CircleCheck,
        Some(ChecksFilter::Passing),
    ),
    ("Failing", IconName::CircleX, Some(ChecksFilter::Failing)),
];

/// A menu of one choice among `options`, ticking the current one.
pub(super) fn choose<T: Clone + PartialEq + 'static>(
    menu: PopupMenu,
    owner: &WeakEntity<ListPage>,
    options: &[Offer<T>],
    current: &T,
    apply: impl Fn(&mut ListPage, T, &mut Context<ListPage>) + Clone + 'static,
) -> PopupMenu {
    let menu = menu.check_side(Side::Right);
    options.iter().fold(menu, |menu, (label, icon, value)| {
        let (owner, value, apply) = (owner.clone(), value.clone(), apply.clone());
        menu.item(
            PopupMenuItem::new(label.clone())
                .icon(*icon)
                .checked(value == *current)
                .on_click(move |_, _, cx| {
                    let value = value.clone();
                    let _ = owner.update(cx, |this, cx| apply(this, value, cx));
                }),
        )
    })
}

pub(super) fn options<T: Clone>(list: &[Choice<T>]) -> Vec<Offer<T>> {
    list.iter()
        .map(|(label, icon, value)| ((*label).into(), *icon, value.clone()))
        .collect()
}

/// `none`, then each name. The chosen one stays offered when no row has it any more.
pub(super) fn named(
    none: &'static str,
    icon: &IconName,
    names: impl IntoIterator<Item = String>,
    chosen: Option<&String>,
) -> Vec<Offer<Option<String>>> {
    let mut names: Vec<String> = names.into_iter().filter(|name| !name.is_empty()).collect();
    names.extend(chosen.cloned());
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    std::iter::once((none.into(), IconName::Layers, None))
        .chain(
            names
                .into_iter()
                .map(|name| (name.clone().into(), *icon, Some(name))),
        )
        .collect()
}

/// What a row of the "Filters" menu says: what it narrows, and to what.
pub(super) fn said_value(label: &str, value: &str) -> SharedString {
    format!("{label}: {value}").into()
}

pub(super) fn said_list(label: &str, picked: &[String]) -> SharedString {
    match picked {
        [] => said_value(label, "Any"),
        [only] => said_value(label, only),
        all => said_value(label, &format!("{} selected", all.len())),
    }
}

/// Adds a submenu of one choice among `choices`, which names the current one.
pub(super) fn pick_one<T: Clone + PartialEq + 'static>(
    owner: &WeakEntity<ListPage>,
    label: &'static str,
    choices: &'static [Choice<T>],
    now: T,
    apply: impl Fn(&mut ListPage, T, &mut Context<ListPage>) + Clone + 'static,
) -> impl FnOnce(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu {
    let owner = owner.clone();
    move |menu, window, cx| {
        let current = choices.iter().find(|(.., value)| *value == now);
        let (name, icon, _) = current.unwrap_or(&choices[0]);
        menu.submenu_with_icon(
            Some(Icon::new(*icon)),
            said_value(label, name),
            window,
            cx,
            move |menu, _, _| choose(menu, &owner, &options(choices), &now, apply.clone()),
        )
    }
}

/// A button of the bar, as tall as its search.
pub(super) fn bar_button(id: &'static str) -> Button {
    Button::new(id).outline().h(px(32.)).px(px(11.))
}

pub(super) fn sort_button(id: &'static str, now: &str) -> Button {
    bar_button(id)
        .icon(IconName::ArrowDownUp)
        .label("Sort")
        .accessibility_label(format!("Sort: {now}"))
}

/// "Filters", with how many are set.
pub(super) fn filters_button(id: &'static str, count: usize, cx: &App) -> Button {
    let button = bar_button(id).icon(IconName::ListFilter).label("Filters");
    if count == 0 {
        return button.accessibility_label("Filters");
    }
    button
        .accessibility_label(format!("Filters, {count} set"))
        .child(
            h_flex()
                .justify_center()
                .h(px(18.))
                .min_w(px(18.))
                .px(px(5.))
                .rounded_full()
                .bg(cx.theme().muted)
                .text_xs()
                .child(count.to_string()),
        )
}

/// A choice and how many rows have it.
fn counted(name: &str, count: usize) -> SharedString {
    match count {
        0 => name.to_string().into(),
        count => format!("{name} ({count})").into(),
    }
}

/// Ticks `name` on or off.
pub(super) fn toggle(list: &mut Vec<String>, name: String) {
    match list.iter().position(|each| *each == name) {
        Some(at) => {
            list.remove(at);
        }
        None => list.push(name),
    }
}

/// What the filters offer: what the rows read so far hold. Authors and labels come with how
/// many rows have them.
pub(super) struct Facets {
    pub(super) authors: Vec<(String, usize)>,
    pub(super) labels: Vec<(String, usize)>,
    hosts: Vec<String>,
    projects: Vec<(String, String)>,
}

impl ListPage {
    pub(super) fn facets(&self) -> Facets {
        // By name in lower case: the name as first seen, how many are merged, and how many.
        let mut authors: BTreeMap<String, (String, usize, usize)> = BTreeMap::new();
        let mut labels: BTreeMap<String, (String, usize)> = BTreeMap::new();
        for entry in &self.prs {
            if !entry.row.author.is_empty() {
                let held = authors
                    .entry(entry.row.author.to_lowercase())
                    .or_insert_with(|| (entry.row.author.clone(), 0, 0));
                held.1 += usize::from(entry.row.info.state == "MERGED");
                held.2 += 1;
            }
            for (name, _) in &entry.row.labels {
                labels
                    .entry(name.to_lowercase())
                    .or_insert_with(|| (name.clone(), 0))
                    .1 += 1;
            }
        }
        // What is picked stays offered when no row has it any more.
        for name in &self.pr_filter.labels {
            labels
                .entry(name.to_lowercase())
                .or_insert_with(|| (name.clone(), 0));
        }
        // T3 Code's order: who merged most first, then by how many, then by name.
        let mut authors: Vec<_> = authors.into_values().collect();
        authors.sort_by_key(|(_, merged, count)| (Reverse(*merged), Reverse(*count)));
        let mut labels: Vec<_> = labels.into_values().collect();
        labels.sort_by_key(|(_, count)| Reverse(*count));
        let mut hosts: Vec<String> = self.prs.iter().map(|e| e.repo.domain.clone()).collect();
        hosts.extend(self.pr_filter.host.clone());
        hosts.sort();
        hosts.dedup();
        let mut projects: Vec<(String, String)> = self
            .sources
            .iter()
            .map(|source| {
                (
                    source.project.as_str().to_string(),
                    source.project_name.clone(),
                )
            })
            .collect();
        projects.dedup();
        Facets {
            authors: authors
                .into_iter()
                .map(|(name, _, count)| (name, count))
                .collect(),
            labels,
            hosts,
            projects,
        }
    }

    /// The menu of hosts, which shows only its icon once one is picked.
    pub(super) fn host_menu(
        &self,
        hosts: Vec<String>,
        current: Option<String>,
        apply: impl Fn(&mut Self, Option<String>, &mut Context<Self>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let owner = cx.entity().downgrade();
        let spoken = current.as_deref().unwrap_or("All");
        bar_button("page-host")
            .accessibility_label(format!("Filter by provider: {spoken}"))
            .icon(IconName::Plug2)
            .when(current.is_none(), |button| button.label("All"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let hosts = hosts.iter().cloned();
                let list = named("All", &IconName::Plug2, hosts, current.as_ref());
                choose(menu, &owner, &list, &current, apply.clone())
            })
            .into_any_element()
    }

    fn search_field(&self, cx: &App) -> Input {
        let icon = Icon::new(IconName::Search).size(px(16.));
        Input::new(&self.search)
            .id("page-search")
            .prefix(icon.text_color(cx.theme().muted_foreground.opacity(0.8)))
    }

    fn refresh_button(&self, cx: &mut Context<Self>) -> Button {
        Button::new("page-refresh")
            .icon(IconName::RefreshCw)
            .accessibility_label(format!("Refresh {}", self.kind.noun()))
            .tooltip(format!("Refresh {}", self.kind.noun()))
            .loading(self.pending > 0)
            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
    }

    /// The search and `menus` in one line, over the list and scrolling with it.
    pub(super) fn bar(
        &self,
        menus: Vec<AnyElement>,
        note: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The header has them now; one input is drawn in one place.
        let away = self.condensed;
        let alone = self.width < SEARCH_ALONE_W;
        v_flex()
            .w_full()
            .pt_6()
            .pb_4()
            .gap_3()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .h(px(32.))
                            .map(|this| match alone {
                                true => this.w_full(),
                                false => this.flex_1().min_w(px(192.)),
                            })
                            .when(!away, |this| this.child(self.search_field(cx))),
                    )
                    .children(menus)
                    .child(div().size(px(32.)).when(!away, |this| {
                        this.child(self.refresh_button(cx).outline().size(px(32.)))
                    })),
            )
            .children(self.naming_row(cx))
            .children(note.map(|note| {
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(note)
            }))
            .into_any_element()
    }

    pub(super) fn pr_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let filter = &self.pr_filter;
        let sort = filter.sort;
        let sorted = SORTS.iter().find(|(.., value)| *value == sort);
        let owner = cx.entity().downgrade();
        let sort_owner = owner.clone();
        let count = usize::from(filter.state != PrListState::Open)
            + usize::from(filter.involvement != PrInvolvement::All)
            + usize::from(filter.draft.is_some())
            + usize::from(filter.review.is_some())
            + usize::from(filter.checks.is_some())
            + usize::from(filter.author.is_some())
            + filter.labels.len()
            + usize::from(filter.host.is_some())
            + usize::from(filter.project.is_some());
        let facets = std::rc::Rc::new(self.facets());
        let hosts = facets.hosts.clone();
        let current = filter.clone();
        let gitlab = (filter.review.is_some() || filter.checks.is_some())
            && self
                .prs
                .iter()
                .any(|entry| entry.repo.host == perihelion_git::PrHost::GitLab);
        let note = gitlab.then_some(
            "GitLab cannot filter its list by review or checks, so its merge requests are shown \
             unfiltered by them.",
        );
        let menus = vec![
            sort_button("pr-sort", sorted.unwrap_or(&SORTS[0]).0)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    choose(menu, &sort_owner, &options(&SORTS), &sort, |this, v, cx| {
                        this.narrow_prs(cx, |filter| filter.sort = v)
                    })
                })
                .into_any_element(),
            filters_button("pr-filters", count, cx)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
                    pr_filter_menu(menu, &owner, &current, &facets, window, cx)
                })
                .into_any_element(),
            self.views_button(cx).into_any_element(),
            self.host_menu(
                hosts,
                filter.host.clone(),
                |this, host, cx| this.narrow_prs(cx, |filter| filter.host = host),
                cx,
            ),
        ];
        self.bar(menus, note, cx)
    }

    /// The page's part of the window's header: its title, and on the Pull requests page, once
    /// the bar is scrolled away, the filters used most and the search.
    pub(crate) fn header(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let searching = self.search.focus_handle(cx).is_focused(window)
            || !self.search.read(cx).value().is_empty();
        let row = h_flex()
            .flex_1()
            .min_w_0()
            .pl_2()
            .gap_3()
            .text_sm()
            .font_medium();
        let title = div().min_w_0().truncate().child(self.kind.title());
        if !self.condensed {
            return row.child(title).into_any_element();
        }
        let filter = &self.pr_filter;
        let hosts = self.facets().hosts;
        let muted = cx.theme().muted_foreground;
        row.when(!searching, |this| {
            this.child(title)
                .child(div().text_color(muted.opacity(0.6)).child("/"))
        })
        .child(
            h_flex()
                .gap_1p5()
                .child(compact_menu(
                    "page-head-state",
                    "Filter by state",
                    options(&STATES),
                    filter.state,
                    |this, v, cx| this.narrow_prs(cx, |filter| filter.state = v),
                    cx,
                ))
                .child(compact_menu(
                    "page-head-who",
                    "Filter by involvement",
                    options(&INVOLVEMENT),
                    filter.involvement,
                    |this, v, cx| this.narrow_prs(cx, |filter| filter.involvement = v),
                    cx,
                ))
                .when(hosts.len() > 1, |this| {
                    this.child(compact_menu(
                        "page-head-host",
                        "Filter by host",
                        named("All", &IconName::Plug2, hosts, filter.host.as_ref()),
                        filter.host.clone(),
                        |this, v, cx| this.narrow_prs(cx, |filter| filter.host = v),
                        cx,
                    ))
                }),
        )
        .child(div().flex_1())
        .child(match searching {
            true => div()
                .w(HEADER_SEARCH_W)
                .child(self.search_field(cx).small())
                .into_any_element(),
            false => Button::new("page-head-search")
                .ghost()
                .small()
                .icon(IconName::Search)
                .accessibility_label("Search pull requests")
                .tooltip("Search pull requests")
                .on_click(cx.listener(|this, _, window, cx| this.focus_search(window, cx)))
                .into_any_element(),
        })
        .child(self.refresh_button(cx).ghost().small())
        // Else the title bar behind takes a drag or a double click as its own.
        .on_mouse_down(gpui_kit::MouseButton::Left, |_, window, _| {
            window.prevent_default()
        })
        .into_any_element()
    }

    fn view_names(&self) -> Vec<String> {
        match self.kind {
            PageKind::PullRequests => self.saved_prs.iter().map(|v| v.name.clone()).collect(),
            PageKind::Issues => self.saved_issues.iter().map(|v| v.name.clone()).collect(),
        }
    }

    /// Whether the filter on screen is what `name` saved.
    fn matches_view(&self, name: &str) -> bool {
        match self.kind {
            PageKind::PullRequests => self
                .saved_prs
                .iter()
                .any(|view| view.name == name && view.filter == self.pr_filter),
            PageKind::Issues => self
                .saved_issues
                .iter()
                .any(|view| view.name == name && view.filter == self.issue_filter),
        }
    }

    /// "Views", or the name of the one picked, starred when the filter has moved from it.
    pub(super) fn views_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let names = self.view_names();
        let selected = self
            .selected_view
            .clone()
            .filter(|name| names.contains(name));
        let modified = selected
            .as_ref()
            .is_some_and(|name| !self.matches_view(name));
        let label = match &selected {
            Some(name) if modified => format!("{name} *"),
            Some(name) => name.clone(),
            None => "Views".to_string(),
        };
        let owner = cx.entity().downgrade();
        bar_button("page-views")
            .label(label.clone())
            .accessibility_label(format!("Saved views: {label}"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let menu = names.iter().fold(menu, |menu, name| {
                    let (owner, named) = (owner.clone(), name.clone());
                    let checked = selected.as_ref() == Some(name) && !modified;
                    menu.item(PopupMenuItem::new(name.clone()).checked(checked).on_click(
                        move |_, window, cx| {
                            let _ =
                                owner.update(cx, |this, cx| this.apply_view(&named, window, cx));
                        },
                    ))
                });
                let save = owner.clone();
                let menu = menu.when(!names.is_empty(), |menu| menu.separator()).item(
                    PopupMenuItem::new("Save current view\u{2026}").on_click(
                        move |_, window, cx| {
                            let _ = save.update(cx, |this, cx| this.name_view(None, window, cx));
                        },
                    ),
                );
                let Some(name) = selected.clone() else {
                    return menu;
                };
                let (update, rename, delete) = (owner.clone(), owner.clone(), owner.clone());
                let (updated, renamed) = (name.clone(), name.clone());
                menu.when(modified, |menu| {
                    menu.item(
                        PopupMenuItem::new("Update saved view").on_click(move |_, _, cx| {
                            let _ = update.update(cx, |this, cx| this.update_view(&updated, cx));
                        }),
                    )
                })
                .item(
                    PopupMenuItem::new("Rename view\u{2026}").on_click(move |_, window, cx| {
                        let _ = rename.update(cx, |this, cx| {
                            this.name_view(Some(renamed.clone()), window, cx)
                        });
                    }),
                )
                .item(PopupMenuItem::new("Delete view").on_click(move |_, _, cx| {
                    let _ = delete.update(cx, |this, cx| this.delete_view(&name, cx));
                }))
            })
    }

    pub(super) fn naming_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.naming.as_ref()?;
        Some(
            h_flex()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.name).id("page-view-name")),
                )
                .child(
                    Button::new("page-view-save")
                        .primary()
                        .xsmall()
                        .label("Save")
                        .on_click(cx.listener(|this, _, _, cx| this.save_name(cx))),
                )
                .child(
                    Button::new("page-view-cancel")
                        .ghost()
                        .xsmall()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.naming = None;
                            this.notice = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// Writes the saved views, keeping this page's list in step with what was stored.
    fn save_views(
        &mut self,
        cx: &mut Context<Self>,
        prs: impl FnOnce(&mut Vec<SavedPrView>),
        issues: impl FnOnce(&mut Vec<SavedIssueView>),
    ) {
        let kind = self.kind;
        let saved = self.engine.update_settings(|settings| match kind {
            PageKind::PullRequests => prs(&mut settings.pull_request_views),
            PageKind::Issues => issues(&mut settings.issue_views),
        });
        match saved {
            Ok(settings) => {
                self.saved_prs = settings.pull_request_views;
                self.saved_issues = settings.issue_views;
                self.notice = None;
            }
            Err(error) => self.notice = Some(format!("Couldn't save the view: {error}").into()),
        }
        cx.notify();
    }

    pub(super) fn apply_view(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let query = match self.kind {
            PageKind::PullRequests => {
                let Some(view) = self.saved_prs.iter().find(|view| view.name == name) else {
                    return;
                };
                let saved: PrListFilter = view.filter.clone();
                let query = saved.query.clone();
                self.narrow_prs(cx, |filter| *filter = saved);
                query
            }
            PageKind::Issues => {
                let Some(view) = self.saved_issues.iter().find(|view| view.name == name) else {
                    return;
                };
                let saved = view.filter.clone();
                let query = saved.query.clone();
                self.narrow_issues(cx, |filter| *filter = saved);
                query
            }
        };
        self.selected_view = Some(name.to_string());
        self.set_search(query, window, cx);
    }

    pub(super) fn name_view(
        &mut self,
        rename: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = rename.clone().unwrap_or_default();
        self.name.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
        self.naming = Some(super::Naming { rename });
        cx.notify();
    }

    pub(super) fn save_name(&mut self, cx: &mut Context<Self>) {
        let Some(naming) = &self.naming else {
            return;
        };
        let rename = naming.rename.clone();
        let name = self.name.read(cx).value().trim().to_string();
        if let Some(error) = name_error(&name, &self.view_names(), rename.as_deref()) {
            self.notice = Some(error.into());
            cx.notify();
            return;
        }
        let (prs, issues) = (self.pr_filter.clone(), self.issue_filter.clone());
        let (first, second) = (name.clone(), name.clone());
        let (from, also) = (rename.clone(), rename);
        self.save_views(
            cx,
            |saved| match saved.iter_mut().find(|v| Some(&v.name) == from.as_ref()) {
                Some(view) => view.name = first,
                // Removed meanwhile, it is saved again.
                None => saved.push(SavedPrView {
                    name: first,
                    filter: prs,
                }),
            },
            |saved| match saved.iter_mut().find(|v| Some(&v.name) == also.as_ref()) {
                Some(view) => view.name = second,
                None => saved.push(SavedIssueView {
                    name: second,
                    filter: issues,
                }),
            },
        );
        if self.notice.is_none() {
            self.selected_view = Some(name);
            self.naming = None;
        }
    }

    fn update_view(&mut self, name: &str, cx: &mut Context<Self>) {
        let (prs, issues) = (self.pr_filter.clone(), self.issue_filter.clone());
        self.save_views(
            cx,
            |saved| {
                if let Some(view) = saved.iter_mut().find(|view| view.name == name) {
                    view.filter = prs;
                }
            },
            |saved| {
                if let Some(view) = saved.iter_mut().find(|view| view.name == name) {
                    view.filter = issues;
                }
            },
        );
    }

    fn delete_view(&mut self, name: &str, cx: &mut Context<Self>) {
        self.selected_view = None;
        self.save_views(
            cx,
            |saved| saved.retain(|view| view.name != name),
            |saved| saved.retain(|view| view.name != name),
        );
    }
}

/// Why `name` cannot name a view, where `rename` is the view that may keep its own.
pub(super) fn name_error(
    name: &str,
    saved: &[String],
    rename: Option<&str>,
) -> Option<&'static str> {
    if name.is_empty() {
        return Some("Name the view.");
    }
    let taken = saved
        .iter()
        .any(|each| Some(each.as_str()) != rename && each.eq_ignore_ascii_case(name));
    taken.then_some("Another view has this name.")
}

/// A menu of the header, named by its current choice.
fn compact_menu<T: Clone + PartialEq + 'static>(
    id: &'static str,
    spoken: &'static str,
    offers: Vec<Offer<T>>,
    now: T,
    apply: impl Fn(&mut ListPage, T, &mut Context<ListPage>) + Clone + 'static,
    cx: &mut Context<ListPage>,
) -> impl IntoElement {
    let owner = cx.entity().downgrade();
    let current = offers.iter().find(|(.., value)| *value == now);
    let label = current.map_or_else(SharedString::default, |(label, ..)| label.clone());
    Button::new(id)
        .ghost()
        .small()
        .text_color(cx.theme().muted_foreground)
        .label(label.clone())
        .dropdown_caret(true)
        .accessibility_label(format!("{spoken}: {label}"))
        .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
            choose(menu, &owner, &offers, &now, apply.clone())
        })
}

fn pr_filter_menu(
    menu: PopupMenu,
    owner: &WeakEntity<ListPage>,
    current: &PrListFilter,
    facets: &std::rc::Rc<Facets>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    fn set<T: 'static>(
        apply: fn(&mut PrListFilter, T),
    ) -> impl Fn(&mut ListPage, T, &mut Context<ListPage>) + Clone + 'static {
        move |this, value, cx| this.narrow_prs(cx, |filter| apply(filter, value))
    }
    let state = pick_one(
        owner,
        "State",
        &STATES,
        current.state,
        set(|f, v| f.state = v),
    );
    let who = set(|f: &mut PrListFilter, v| f.involvement = v);
    let who = pick_one(owner, "Involvement", &INVOLVEMENT, current.involvement, who);
    let menu = who(state(menu, window, cx), window, cx).separator();
    let (o, now, f) = (owner.clone(), current.author.clone(), facets.clone());
    let menu = menu.submenu_with_icon(
        Some(Icon::new(IconName::UserRound)),
        said_value("Author", now.as_deref().unwrap_or("Anyone")),
        window,
        cx,
        move |menu, _, _| {
            let anyone = std::iter::once(("Anyone".into(), IconName::Layers, None));
            let mut list: Vec<Offer<Option<String>>> = anyone
                .chain(f.authors.iter().map(|(name, count)| {
                    (
                        counted(name, *count),
                        IconName::UserRound,
                        Some(name.clone()),
                    )
                }))
                .collect();
            if let Some(chosen) = &now
                && !f.authors.iter().any(|(name, _)| name == chosen)
            {
                list.push((chosen.clone().into(), IconName::UserRound, now.clone()));
            }
            let menu = menu.scrollable(true).max_h(px(320.));
            choose(menu, &o, &list, &now, set(|f, v| f.author = v))
        },
    );
    let (o, now, f) = (owner.clone(), current.labels.clone(), facets.clone());
    let menu = menu.submenu_with_icon(
        Some(Icon::new(IconName::Tag)),
        said_list("Labels", &now),
        window,
        cx,
        move |menu, _, _| {
            let menu = menu.scrollable(true).max_h(px(320.));
            if f.labels.is_empty() {
                return menu.item(PopupMenuItem::new("No labels found").disabled(true));
            }
            f.labels.iter().fold(menu, |menu, (name, count)| {
                let (owner, label) = (o.clone(), name.clone());
                menu.item(
                    PopupMenuItem::new(counted(name, *count))
                        .checked(now.contains(name))
                        .on_click(move |_, _, cx| {
                            let label = label.clone();
                            let _ = owner.update(cx, |this, cx| {
                                this.narrow_prs(cx, |filter| toggle(&mut filter.labels, label));
                            });
                        }),
                )
            })
        },
    );
    let draft = pick_one(
        owner,
        "Draft",
        &DRAFTS,
        current.draft,
        set(|f, v| f.draft = v),
    );
    let review = pick_one(
        owner,
        "Review",
        &REVIEWS,
        current.review,
        set(|f, v| f.review = v),
    );
    let checks = pick_one(
        owner,
        "Checks",
        &CHECKS,
        current.checks,
        set(|f, v| f.checks = v),
    );
    let menu = checks(review(draft(menu, window, cx), window, cx), window, cx);
    let menu = if facets.hosts.len() > 1 {
        let (o, now, f) = (owner.clone(), current.host.clone(), facets.clone());
        menu.separator().submenu_with_icon(
            Some(Icon::new(IconName::Plug2)),
            said_value("Host", now.as_deref().unwrap_or("All")),
            window,
            cx,
            move |menu, _, _| {
                let list = named(
                    "All",
                    &IconName::Plug2,
                    f.hosts.iter().cloned(),
                    now.as_ref(),
                );
                choose(menu, &o, &list, &now, set(|f, v| f.host = v))
            },
        )
    } else {
        menu
    };
    let (o, now, f) = (owner.clone(), current.project.clone(), facets.clone());
    let picked = f.projects.iter().find(|(id, _)| Some(id) == now.as_ref());
    let said = said_value("Project", picked.map_or("All projects", |(_, name)| name));
    menu.separator().submenu_with_icon(
        Some(Icon::new(IconName::FolderGit2)),
        said,
        window,
        cx,
        move |menu, _, _| {
            let all = std::iter::once(("All projects".into(), IconName::Layers, None));
            let list: Vec<Offer<Option<String>>> = all
                .chain(f.projects.iter().map(|(id, name)| {
                    (name.clone().into(), IconName::FolderGit2, Some(id.clone()))
                }))
                .collect();
            let menu = menu.scrollable(true).max_h(px(320.));
            choose(menu, &o, &list, &now, set(|f, v| f.project = v))
        },
    )
}
