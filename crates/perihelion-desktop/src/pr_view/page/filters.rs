//! The bar above a list: its search, T3 Code's filters and sorts, and the saved views of them.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::{
    Selectable as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, Context, IntoElement, ParentElement as _, SharedString, Styled as _,
    WeakEntity, Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_engine::{
    ChecksFilter, DraftFilter, PrInvolvement, PrListFilter, PrListSort, PrListState, ReviewFilter,
    SavedIssueView, SavedPrView,
};

use super::{ListPage, PageKind};
use crate::motion::Button;

const STATES: [(&str, &str, PrListState); 4] = [
    ("pr-state-all", "All", PrListState::All),
    ("pr-state-open", "Open", PrListState::Open),
    ("pr-state-closed", "Closed", PrListState::Closed),
    ("pr-state-merged", "Merged", PrListState::Merged),
];

const INVOLVEMENT: [(&str, &str, PrInvolvement); 3] = [
    ("pr-who-all", "All", PrInvolvement::All),
    ("pr-who-reviewing", "Reviewing", PrInvolvement::Reviewing),
    ("pr-who-authored", "Authored", PrInvolvement::Authored),
];

pub(super) const SORTS: [(&str, PrListSort); 7] = [
    ("Merge readiness", PrListSort::Ready),
    ("Blocked on me", PrListSort::Blocked),
    ("Recently updated", PrListSort::Updated),
    ("Newest shown", PrListSort::Newest),
    ("Oldest shown", PrListSort::Oldest),
    ("Largest shown", PrListSort::Largest),
    ("Smallest shown", PrListSort::Smallest),
];

/// A menu of one choice among `options`, ticking the current one.
pub(super) fn choose<T: Clone + PartialEq + 'static>(
    menu: PopupMenu,
    owner: &WeakEntity<ListPage>,
    options: &[(SharedString, T)],
    current: &T,
    apply: impl Fn(&mut ListPage, T, &mut Context<ListPage>) + Clone + 'static,
) -> PopupMenu {
    options.iter().fold(menu, |menu, (label, value)| {
        let (owner, value, apply) = (owner.clone(), value.clone(), apply.clone());
        menu.item(
            PopupMenuItem::new(label.clone())
                .checked(value == *current)
                .on_click(move |_, _, cx| {
                    let value = value.clone();
                    let _ = owner.update(cx, |this, cx| apply(this, value, cx));
                }),
        )
    })
}

pub(super) fn options<T: Clone>(list: &[(&str, T)]) -> Vec<(SharedString, T)> {
    list.iter()
        .map(|(label, value)| (SharedString::from(label.to_string()), value.clone()))
        .collect()
}

/// `Anyone`, then each name. The chosen one stays offered when no row has it any more.
pub(super) fn named(
    none: &str,
    names: impl IntoIterator<Item = String>,
    chosen: Option<&String>,
) -> Vec<(SharedString, Option<String>)> {
    let mut names: Vec<String> = names.into_iter().filter(|name| !name.is_empty()).collect();
    names.extend(chosen.cloned());
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    std::iter::once((SharedString::from(none.to_string()), None))
        .chain(
            names
                .into_iter()
                .map(|name| (SharedString::from(name.clone()), Some(name))),
        )
        .collect()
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

    pub(super) fn pr_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let filter = &self.pr_filter;
        let sort = filter.sort;
        let sort_label = SORTS
            .iter()
            .find(|(_, value)| *value == sort)
            .map_or(SORTS[0].0, |(label, _)| label);
        let owner = cx.entity().downgrade();
        let sort_owner = owner.clone();
        let count = usize::from(filter.draft.is_some())
            + usize::from(filter.review.is_some())
            + usize::from(filter.checks.is_some())
            + usize::from(filter.author.is_some())
            + filter.labels.len()
            + usize::from(filter.host.is_some())
            + usize::from(filter.project.is_some());
        let filters_label = match count {
            0 => "Filters".to_string(),
            n => format!("Filters ({n})"),
        };
        let facets = std::rc::Rc::new(self.facets());
        let current = filter.clone();
        let filters_owner = owner.clone();
        let gitlab = (filter.review.is_some() || filter.checks.is_some())
            && self
                .prs
                .iter()
                .any(|entry| entry.repo.host == perihelion_git::PrHost::GitLab);
        v_flex()
            .flex_none()
            .px_3()
            .py_2()
            .gap_1p5()
            .child(Input::new(&self.search).id("page-search"))
            .child(
                h_flex()
                    .gap_1()
                    .children(INVOLVEMENT.map(|(id, label, value)| {
                        Button::new(id)
                            .ghost()
                            .xsmall()
                            .label(label)
                            .accessibility_label(format!("{label} pull requests by involvement"))
                            .selected(filter.involvement == value)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.narrow_prs(cx, |filter| filter.involvement = value);
                            }))
                    })),
            )
            .child(h_flex().gap_1().children(STATES.map(|(id, label, state)| {
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .label(label)
                    .accessibility_label(format!("{label} pull requests"))
                    .selected(filter.state == state)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.narrow_prs(cx, |filter| filter.state = state);
                    }))
            })))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        Button::new("pr-sort")
                            .outline()
                            .xsmall()
                            .label(sort_label)
                            .accessibility_label(format!("Sort pull requests: {sort_label}"))
                            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                                choose(menu, &sort_owner, &options(&SORTS), &sort, |this, v, cx| {
                                    this.narrow_prs(cx, |filter| filter.sort = v)
                                })
                            }),
                    )
                    .child(
                        Button::new("pr-filters")
                            .outline()
                            .xsmall()
                            .label(filters_label.clone())
                            .accessibility_label(filters_label)
                            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, window, cx| {
                                pr_filter_menu(menu, &filters_owner, &current, &facets, window, cx)
                            }),
                    )
                    .child(self.views_button(cx)),
            )
            .children(self.naming_row(cx))
            .when(gitlab, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            "GitLab cannot filter its list by review or checks, so its merge \
                             requests are shown unfiltered by them.",
                        ),
                )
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
        Button::new("page-views")
            .outline()
            .xsmall()
            .label(label.clone())
            .accessibility_label(format!("Saved views: {label}"))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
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
    let o = owner.clone();
    let now = current.review;
    let menu = menu.submenu("Review", window, cx, move |menu, _, _| {
        let list = [
            ("All", None),
            ("Approved", Some(ReviewFilter::Approved)),
            ("Changes requested", Some(ReviewFilter::ChangesRequested)),
            ("Review required", Some(ReviewFilter::ReviewRequired)),
            ("No reviews", Some(ReviewFilter::None)),
        ];
        choose(menu, &o, &options(&list), &now, set(|f, v| f.review = v))
    });
    let o = owner.clone();
    let now = current.checks;
    let menu = menu.submenu("Checks", window, cx, move |menu, _, _| {
        let list = [
            ("All", None),
            ("Passing", Some(ChecksFilter::Passing)),
            ("Failing", Some(ChecksFilter::Failing)),
        ];
        choose(menu, &o, &options(&list), &now, set(|f, v| f.checks = v))
    });
    let o = owner.clone();
    let now = current.draft;
    let menu = menu.submenu("Drafts", window, cx, move |menu, _, _| {
        let list = [
            ("All", None),
            ("Drafts only", Some(DraftFilter::Only)),
            ("Hide drafts", Some(DraftFilter::Hide)),
        ];
        choose(menu, &o, &options(&list), &now, set(|f, v| f.draft = v))
    });
    let (o, now, f) = (owner.clone(), current.author.clone(), facets.clone());
    let menu = menu.submenu("Author", window, cx, move |menu, _, _| {
        let mut list: Vec<(SharedString, Option<String>)> =
            std::iter::once((SharedString::from("Anyone"), None))
                .chain(
                    f.authors
                        .iter()
                        .map(|(name, count)| (counted(name, *count), Some(name.clone()))),
                )
                .collect();
        if let Some(chosen) = &now
            && !f.authors.iter().any(|(name, _)| name == chosen)
        {
            list.push((chosen.clone().into(), now.clone()));
        }
        let menu = menu.scrollable(true).max_h(px(320.));
        choose(menu, &o, &list, &now, set(|f, v| f.author = v))
    });
    let (o, now, f) = (owner.clone(), current.labels.clone(), facets.clone());
    let menu = menu.submenu("Labels", window, cx, move |menu, _, _| {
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
    });
    let (o, now, f) = (owner.clone(), current.host.clone(), facets.clone());
    let menu = menu.submenu("Host", window, cx, move |menu, _, _| {
        let list = named("All", f.hosts.iter().cloned(), now.as_ref());
        choose(menu, &o, &list, &now, set(|f, v| f.host = v))
    });
    let (o, now, f) = (owner.clone(), current.project.clone(), facets.clone());
    menu.submenu("Project", window, cx, move |menu, _, _| {
        let list: Vec<(SharedString, Option<String>)> =
            std::iter::once((SharedString::from("All projects"), None))
                .chain(
                    f.projects
                        .iter()
                        .map(|(id, name)| (SharedString::from(name.clone()), Some(id.clone()))),
                )
                .collect();
        let menu = menu.scrollable(true).max_h(px(320.));
        choose(menu, &o, &list, &now, set(|f, v| f.project = v))
    })
}
