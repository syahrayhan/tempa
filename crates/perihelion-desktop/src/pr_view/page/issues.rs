//! The "Issues" page's rows and filters, over the repositories and connected trackers of
//! every project.

use std::collections::{BTreeMap, HashMap};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::Input,
    list::ListItem,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Styled as _, WeakEntity, Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_core::ProjectId;
use perihelion_engine::{IssueListFilter, IssueWho, PageSource, PrListState, TrackerIssue};
use perihelion_git::{Assignee, IssueInfo, IssueState, ItemRef, Mine, PrHost, RepoId};

use super::filters::{choose, named, options, toggle};
use super::{Lane, Line, ListPage, PageEvent, Placed, key, open_in_browser};
use crate::motion::Button;
use crate::pr_view::error_text;

const STATES: [(&str, &str, PrListState); 3] = [
    ("issue-state-all", "All", PrListState::All),
    ("issue-state-open", "Open", PrListState::Open),
    ("issue-state-closed", "Closed", PrListState::Closed),
];

const WHO: [(&str, &str, IssueWho); 4] = [
    ("issue-who-all", "All", IssueWho::All),
    ("issue-who-assigned", "Assigned", IssueWho::Assigned),
    ("issue-who-authored", "Authored", IssueWho::Authored),
    ("issue-who-mentioned", "Mentioned", IssueWho::Mentioned),
];

const SORTS: [(&str, bool); 2] = [("Recently updated", false), ("Newest", true)];

/// Where a listed issue lives.
#[derive(Clone, Debug)]
pub(super) enum IssueSource {
    Repository(RepoId, IssueInfo),
    Tracker(TrackerIssue),
}

/// A listed issue and the project it was read for.
#[derive(Clone, Debug)]
pub(super) struct IssueEntry {
    pub(super) source: PageSource,
    pub(super) of: IssueSource,
}

/// Names one issue among every project's.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum IssueKey {
    Repository(RepoId, u64),
    Tracker(String, String),
}

impl IssueEntry {
    pub(super) fn key(&self) -> IssueKey {
        match &self.of {
            IssueSource::Repository(repo, issue) => {
                IssueKey::Repository(repo.clone(), issue.number)
            }
            IssueSource::Tracker(issue) => {
                IssueKey::Tracker(issue.account.clone(), issue.key.clone())
            }
        }
    }

    fn labels(&self) -> &[String] {
        match &self.of {
            IssueSource::Repository(_, issue) => &issue.labels,
            IssueSource::Tracker(issue) => &issue.labels,
        }
    }

    /// The server it is on.
    fn host(&self) -> String {
        match &self.of {
            IssueSource::Repository(repo, _) => repo.domain.to_ascii_lowercase(),
            IssueSource::Tracker(issue) => issue
                .url
                .split_once("://")
                .and_then(|(_, rest)| rest.split('/').next())
                .unwrap_or_default()
                .to_ascii_lowercase(),
        }
    }

    /// Names its row in the list.
    fn row_name(&self) -> String {
        match &self.of {
            IssueSource::Repository(repo, issue) => format!("{}#{}", repo.slug(), issue.number),
            IssueSource::Tracker(issue) => format!("{}:{}", self.group(), issue.key),
        }
    }

    /// The heading it goes under.
    fn group(&self) -> String {
        match &self.of {
            IssueSource::Repository(repo, _) => repo.path.clone(),
            IssueSource::Tracker(issue) => {
                format!("{} \u{b7} {}", issue.kind.name(), self.source.project_name)
            }
        }
    }
}

/// What the hosts and trackers are asked for.
fn asked(filter: &IssueListFilter) -> (IssueState, String, perihelion_git::IssueFilter) {
    let state = match filter.state {
        PrListState::Closed | PrListState::Merged => IssueState::Closed,
        PrListState::All => IssueState::All,
        PrListState::Open => IssueState::Open,
    };
    let assignee = match &filter.assignee {
        Some(name) => Some(Assignee::Named(name.clone())),
        None => (filter.who == IssueWho::Assigned).then_some(Assignee::Me),
    };
    let narrowed = perihelion_git::IssueFilter {
        assignee,
        mine: match filter.who {
            IssueWho::Authored => Some(Mine::Authored),
            IssueWho::Mentioned => Some(Mine::Mentioned),
            IssueWho::All | IssueWho::Assigned => None,
        },
        labels: filter.labels.clone(),
        newest: filter.newest,
    };
    (state, filter.query.clone(), narrowed)
}

/// Whether only GitHub can answer `filter`.
fn github_only(filter: &IssueListFilter) -> bool {
    matches!(filter.who, IssueWho::Authored | IssueWho::Mentioned)
}

impl ListPage {
    /// Reads one repository's issues, and once its labels and people.
    pub(super) async fn read_issues(
        lane: &Lane,
        cx: &mut gpui_kit::AsyncApp,
        source: PageSource,
        repo: RepoId,
        filter: IssueListFilter,
        choices: bool,
        limit: usize,
    ) -> Option<()> {
        let this = &lane.page;
        if github_only(&filter) && repo.host != PrHost::GitHub {
            return this
                .update(cx, |this, cx| this.took_issues(&key(&repo), Vec::new(), cx))
                .ok();
        }
        let (folder, of) = (source.folder.clone(), repo.clone());
        let found = lane
            .run(cx, move || {
                let (state, query, filter) = asked(&filter);
                perihelion_git::list_issues_in(&folder, &of, state, &query, &filter, limit)
                    .map_err(error_text)
            })
            .await;
        let folder = source.folder.clone();
        this.update(cx, |this, cx| match found {
            Ok(found) => {
                this.problems.remove(&repo.path);
                this.read_any = true;
                this.more |= found.len() >= limit;
                let entries = found
                    .into_iter()
                    .map(|issue| IssueEntry {
                        source: source.clone(),
                        of: IssueSource::Repository(repo.clone(), issue),
                    })
                    .collect();
                this.took_issues(&key(&repo), entries, cx);
            }
            Err(error) => this.failed(&repo.path, error, cx),
        })
        .ok()?;
        if choices {
            let of = repo.clone();
            let found = lane
                .run(cx, move || perihelion_git::issue_choices(&folder, &of))
                .await;
            match found {
                Ok(found) => this
                    .update(cx, |this, _| {
                        this.choices.insert(key(&repo), found);
                    })
                    .ok()?,
                Err(error) => log::warn!("couldn't read labels and people: {error}"),
            }
        }
        Some(())
    }

    /// Reads the issues of the teams or projects `source`'s project reads.
    pub(super) async fn read_tracker(
        lane: &Lane,
        cx: &mut gpui_kit::AsyncApp,
        source: PageSource,
        account: String,
    ) -> Option<()> {
        let this = &lane.page;
        #[cfg(test)]
        if this.read_with(cx, |this, _| this.hold_trackers).ok()? {
            std::future::pending::<()>().await;
        }
        let (engine, filter, limit) = this
            .read_with(cx, |this, _| {
                (this.engine.clone(), this.issue_filter.clone(), this.limit)
            })
            .ok()?;
        let project = source.project.clone();
        let of = format!("tracker {account} {}", project.as_str());
        if github_only(&filter) {
            return this
                .update(cx, |this, cx| this.took_issues(&of, Vec::new(), cx))
                .ok();
        }
        let found = lane
            .run(cx, move || {
                let (state, query, filter) = asked(&filter);
                engine
                    .tracker_issues(&project, state, &query, &filter, limit)
                    .map_err(|error| error.to_string())
            })
            .await;
        this.update(cx, |this, cx| {
            let name = format!("Tracker of {}", source.project_name);
            match found {
                Ok(found) => {
                    this.problems.remove(&name);
                    this.read_any = true;
                    this.more |= found.len() >= limit;
                    let entries = found
                        .into_iter()
                        .map(|issue| IssueEntry {
                            source: source.clone(),
                            of: IssueSource::Tracker(issue),
                        })
                        .collect();
                    this.took_issues(&of, entries, cx);
                }
                Err(error) => this.failed(&name, error, cx),
            }
        })
        .ok()
    }

    /// Puts `entries` in place of what `of` gave before. A tracker issue two projects read is
    /// held for each, and listed once.
    pub(super) fn took_issues(
        &mut self,
        of: &str,
        entries: Vec<IssueEntry>,
        cx: &mut Context<Self>,
    ) {
        let from = |entry: &IssueEntry| match &entry.of {
            IssueSource::Repository(repo, _) => key(repo),
            IssueSource::Tracker(issue) => format!(
                "tracker {} {}",
                issue.account,
                entry.source.project.as_str()
            ),
        };
        self.issues.retain(|entry| from(entry) != of);
        self.issues.extend(entries);
        self.act();
        cx.notify();
    }

    pub(super) fn narrow_issues(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut IssueListFilter),
    ) {
        let before = self.issue_filter.clone();
        change(&mut self.issue_filter);
        let filter = self.issue_filter.clone();
        let saved = self
            .engine
            .update_settings(|settings| settings.issue_filter = filter);
        if let Err(error) = saved {
            log::warn!("couldn't keep the filter: {error}");
        }
        self.act();
        let (old, new) = (asked(&before), asked(&self.issue_filter));
        if old != new {
            // Rows of the old choice would stay under a failed read.
            self.issues.clear();
            self.reload(cx);
        }
        cx.notify();
    }

    /// The headings on screen, by name, and under each the rows in the order their host
    /// gave them.
    pub(super) fn issue_groups(&self) -> BTreeMap<String, Vec<usize>> {
        let filter = &self.issue_filter;
        let shown = |entry: &IssueEntry| {
            let hidden = filter
                .hidden_projects
                .iter()
                .any(|project| entry.source.project.as_str() == project);
            let elsewhere = filter
                .host
                .as_ref()
                .is_some_and(|host| !entry.host().eq_ignore_ascii_case(host));
            !hidden && !elsewhere
        };
        // Of a tracker issue two projects read, the first shown project's in the sidebar.
        let place = |entry: &IssueEntry| self.sources.iter().position(|each| *each == entry.source);
        let mut first: HashMap<(&str, &str), &IssueEntry> = HashMap::new();
        for entry in self.issues.iter().filter(|entry| shown(entry)) {
            if let IssueSource::Tracker(issue) = &entry.of {
                let held = first.entry((&issue.account, &issue.key)).or_insert(entry);
                if place(entry) < place(held) {
                    *held = entry;
                }
            }
        }
        let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (at, entry) in self.issues.iter().enumerate() {
            let listed = match &entry.of {
                IssueSource::Tracker(issue) => first
                    .get(&(issue.account.as_str(), issue.key.as_str()))
                    .is_some_and(|held| std::ptr::eq(*held, entry)),
                IssueSource::Repository(..) => shown(entry),
            };
            if listed {
                groups.entry(entry.group()).or_default().push(at);
            }
        }
        groups
    }

    pub(super) fn render_issue_rows(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let groups = self.issue_groups();
        if groups.is_empty() {
            let narrowed = self.issue_filter
                != IssueListFilter {
                    newest: self.issue_filter.newest,
                    ..IssueListFilter::default()
                };
            return self.render_empty(narrowed, cx);
        }
        let mut lines = Vec::new();
        let mut row = 0;
        for (label, entries) in groups {
            lines.push(Placed::other(Line::Group(label.clone(), entries.len())));
            if self.folded.contains(&label) {
                continue;
            }
            for at in entries {
                let line = Line::Issue {
                    name: self.issues[at].row_name(),
                };
                lines.push(Placed { line, at, row });
                row += 1;
            }
        }
        let list = self.list_of(lines, cx);
        div()
            .id("issue-list")
            .size_full()
            .child(list)
            .into_any_element()
    }

    pub(super) fn issue_row(&self, at: usize, line: usize, cx: &mut Context<Self>) -> AnyElement {
        let entry = &self.issues[at];
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let (name, title, url, state) = match &entry.of {
            IssueSource::Repository(_, issue) => (
                format!("#{}", issue.number),
                issue.title.clone(),
                issue.url.clone(),
                None,
            ),
            IssueSource::Tracker(issue) => (
                issue.key.clone(),
                issue.title.clone(),
                issue.url.clone(),
                Some(issue.state.clone()),
            ),
        };
        let facts = std::iter::once(entry.source.project_name.clone())
            .chain(state)
            .chain(entry.labels().iter().cloned())
            .collect::<Vec<_>>()
            .join(" \u{b7} ");
        let selected = self.selected_issue.as_ref() == Some(&entry.key());
        let item = ListItem::new(SharedString::from(format!(
            "issue-row:{}",
            entry.row_name()
        )))
        .selected(selected)
        .px_3p5()
        .py_2p5()
        .w_full()
        .min_w_0()
        .accessibility_label(format!("{name} {title}"))
        .on_click(cx.listener(move |this, _, window, cx| this.pick_issue(at, window, cx)))
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .font_family(mono)
                                .text_color(muted)
                                .child(name.clone()),
                        )
                        .child(div().flex_1().min_w_0().text_sm().truncate().child(title)),
                )
                .child(div().text_xs().truncate().text_color(muted).child(facts)),
        );
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .pr_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().flex_1().min_w_0().child(item))
            .child(
                Button::new(("issue-start", line))
                    .outline()
                    .xsmall()
                    .icon(IconName::Play)
                    .accessibility_label(format!("Start thread on {name}"))
                    .tooltip("New thread that works on this issue")
                    .on_click(cx.listener(move |this, _, _, cx| this.start_from(at, cx))),
            )
            .child(
                Button::new(("issue-open", line))
                    .ghost()
                    .xsmall()
                    .icon(IconName::ExternalLink)
                    .accessibility_label(format!("Open issue {name} in the browser"))
                    .tooltip("Open in browser")
                    .on_click(open_in_browser(&url)),
            )
            .into_any_element()
    }

    fn start_from(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.issues.get(at) else {
            return;
        };
        let project = entry.source.project.clone();
        cx.emit(match &entry.of {
            IssueSource::Repository(_, issue) => PageEvent::StartFromIssue {
                project,
                issue: Box::new(issue.clone()),
            },
            IssueSource::Tracker(issue) => PageEvent::StartFromTrackerIssue {
                project,
                account: issue.account.clone(),
                key: issue.key.clone(),
            },
        });
    }

    /// Shows the issue at `at` beside the list, in its own project.
    pub(super) fn pick_issue(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.issues.get(at) else {
            return;
        };
        let (source, key) = (entry.source.clone(), entry.key());
        self.show_issue_of(source, key, window, cx);
    }

    /// Shows the issue `key` of `source`'s project, as a row or a link names it.
    pub(crate) fn show_issue_of(
        &mut self,
        source: PageSource,
        key: IssueKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_issue = Some(key.clone());
        let project = source.project.clone();
        self.column(&source, window, cx)
            .update(cx, |view, cx| match key {
                IssueKey::Repository(repo, number) => {
                    view.show_issue(Some(repo), number, window, cx);
                }
                IssueKey::Tracker(account, key) => {
                    view.set_project(project);
                    view.show_tracker_issue(account, key, window, cx);
                }
            });
        cx.notify();
    }

    /// Opens the new issue form for `project`.
    fn open_new_issue(&mut self, project: &ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self
            .sources
            .iter()
            .find(|source| source.project == *project)
            .cloned()
        else {
            return;
        };
        let project = source.project.clone();
        self.selected_issue = None;
        self.column(&source, window, cx).update(cx, |view, cx| {
            view.set_project(project);
            view.open_new_issue(window, cx);
        });
        self.new_issue = true;
        cx.notify();
    }

    fn new_issue_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut projects: Vec<(ProjectId, String)> = self
            .sources
            .iter()
            .map(|source| (source.project.clone(), source.project_name.clone()))
            .collect();
        projects.dedup();
        let button = Button::new("issue-new")
            .outline()
            .xsmall()
            .label("New issue")
            .accessibility_label("New issue");
        match projects.as_slice() {
            [] => button.into_any_element(),
            [(only, _)] => {
                let only = only.clone();
                button
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_new_issue(&only, window, cx)
                    }))
                    .into_any_element()
            }
            _ => {
                let owner = cx.entity().downgrade();
                button
                    .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                        let menu = menu.scrollable(true).max_h(px(320.));
                        projects.iter().fold(menu, |menu, (id, name)| {
                            let (owner, id) = (owner.clone(), id.clone());
                            menu.item(PopupMenuItem::new(name.clone()).on_click(
                                move |_, window, cx| {
                                    let _ = owner.update(cx, |this, cx| {
                                        this.open_new_issue(&id, window, cx)
                                    });
                                },
                            ))
                        })
                    })
                    .into_any_element()
            }
        }
    }

    pub(super) fn issue_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let filter = &self.issue_filter;
        let newest = filter.newest;
        let sort_label = if newest { "Newest" } else { "Recently updated" };
        let owner = cx.entity().downgrade();
        let sort_owner = owner.clone();
        let count = usize::from(filter.assignee.is_some())
            + filter.labels.len()
            + usize::from(filter.host.is_some())
            + usize::from(!filter.hidden_projects.is_empty());
        let filters_label = match count {
            0 => "Filters".to_string(),
            n => format!("Filters ({n})"),
        };
        let current = filter.clone();
        let mut labels: Vec<String> = self
            .choices
            .values()
            .flat_map(|choices| choices.labels.iter().cloned())
            .chain(self.issues.iter().flat_map(|e| e.labels().iter().cloned()))
            .chain(filter.labels.iter().cloned())
            .collect();
        labels.sort_by_key(|name| name.to_lowercase());
        labels.dedup();
        let people: Vec<String> = self
            .choices
            .values()
            .flat_map(|choices| choices.people.iter().map(|who| who.name.clone()))
            .collect();
        let mut hosts: Vec<String> = self.issues.iter().map(IssueEntry::host).collect();
        hosts.extend(filter.host.clone());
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
        let facets = std::rc::Rc::new((labels, people, hosts, projects));
        let others = github_only(filter);
        v_flex()
            .flex_none()
            .px_3()
            .py_2()
            .gap_1p5()
            .child(Input::new(&self.search).id("page-search"))
            .child(h_flex().gap_1().children(STATES.map(|(id, label, state)| {
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .label(label)
                    .accessibility_label(format!("{label} issues"))
                    .selected(filter.state == state)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.narrow_issues(cx, |filter| filter.state = state);
                    }))
            })))
            .child(h_flex().gap_1().children(WHO.map(|(id, label, who)| {
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .label(label)
                    .accessibility_label(format!("{label} issues by involvement"))
                    .selected(filter.who == who)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.narrow_issues(cx, |filter| filter.who = who);
                    }))
            })))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        Button::new("issue-sort")
                            .outline()
                            .xsmall()
                            .label(sort_label)
                            .accessibility_label(format!("Sort issues: {sort_label}"))
                            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                                let list = options(&SORTS);
                                choose(menu, &sort_owner, &list, &newest, |this, v, cx| {
                                    this.narrow_issues(cx, |filter| filter.newest = v)
                                })
                            }),
                    )
                    .child(
                        Button::new("issue-filters")
                            .outline()
                            .xsmall()
                            .label(filters_label.clone())
                            .accessibility_label(filters_label)
                            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, window, cx| {
                                issue_filter_menu(menu, &owner, &current, &facets, window, cx)
                            }),
                    )
                    .child(self.views_button(cx))
                    .child(self.new_issue_button(cx)),
            )
            .children(self.naming_row(cx))
            .when(others, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            "Only GitHub can list the issues you wrote or were mentioned in, so \
                             GitLab, Linear and Jira are left out.",
                        ),
                )
            })
            .into_any_element()
    }

    /// Opens the issue a link names, of the project the link was followed in.
    pub(crate) fn show_item(
        &mut self,
        source: PageSource,
        item: ItemRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_issue_of(
            source,
            IssueKey::Repository(item.repo, item.number),
            window,
            cx,
        );
    }
}

type Facets = (Vec<String>, Vec<String>, Vec<String>, Vec<(String, String)>);

fn issue_filter_menu(
    menu: PopupMenu,
    owner: &WeakEntity<ListPage>,
    current: &IssueListFilter,
    facets: &std::rc::Rc<Facets>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let (o, now, f) = (owner.clone(), current.assignee.clone(), facets.clone());
    let menu = menu.submenu("Assignee", window, cx, move |menu, _, _| {
        let list = named("Anyone", f.1.iter().cloned(), now.as_ref());
        let menu = menu.scrollable(true).max_h(px(320.));
        choose(menu, &o, &list, &now, |this, v, cx| {
            this.narrow_issues(cx, |filter| filter.assignee = v)
        })
    });
    let (o, now, f) = (owner.clone(), current.labels.clone(), facets.clone());
    let menu = menu.submenu("Labels", window, cx, move |menu, _, _| {
        let menu = menu.scrollable(true).max_h(px(320.));
        if f.0.is_empty() {
            return menu.item(PopupMenuItem::new("No labels found").disabled(true));
        }
        f.0.iter().fold(menu, |menu, name| {
            let (owner, label) = (o.clone(), name.clone());
            menu.item(
                PopupMenuItem::new(name.clone())
                    .checked(now.contains(name))
                    .on_click(move |_, _, cx| {
                        let label = label.clone();
                        let _ = owner.update(cx, |this, cx| {
                            this.narrow_issues(cx, |filter| toggle(&mut filter.labels, label));
                        });
                    }),
            )
        })
    });
    let (o, now, f) = (owner.clone(), current.host.clone(), facets.clone());
    let menu = menu.submenu("Host", window, cx, move |menu, _, _| {
        let list = named("All", f.2.iter().cloned(), now.as_ref());
        choose(menu, &o, &list, &now, |this, v, cx| {
            this.narrow_issues(cx, |filter| filter.host = v)
        })
    });
    let (o, hidden, f) = (
        owner.clone(),
        current.hidden_projects.clone(),
        facets.clone(),
    );
    menu.submenu("Projects", window, cx, move |menu, _, _| {
        f.3.iter()
            .fold(menu.scrollable(true).max_h(px(320.)), |menu, (id, name)| {
                let (owner, id) = (o.clone(), id.clone());
                menu.item(
                    PopupMenuItem::new(name.clone())
                        .checked(!hidden.contains(&id))
                        .on_click(move |_, _, cx| {
                            let id = id.clone();
                            let _ = owner.update(cx, |this, cx| {
                                this.narrow_issues(cx, |filter| {
                                    toggle(&mut filter.hidden_projects, id)
                                });
                            });
                        }),
                )
            })
    })
}
