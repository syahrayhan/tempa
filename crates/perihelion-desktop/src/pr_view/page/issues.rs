//! The "Issues" page's rows and filters, over the repositories and connected trackers of
//! every project.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
};
use gpui_kit::{
    Anchor, AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, WeakEntity, Window, div, px,
};
use perihelion_core::ProjectId;
use perihelion_engine::{IssueListFilter, IssueWho, PageSource, PrListState, TrackerIssue};
use perihelion_git::{Assignee, IssueFacts, IssueInfo, IssueState, ItemRef, Mine, PrHost, RepoId};

use super::filters::{
    Choice, SEARCH_ALONE_W, bar_button, choose, filters_button, named, options, pick_one,
    said_list, said_value, sort_button, toggle,
};
use super::panel::Opened;
use super::rows::{host_icon, host_name};
use super::{Lane, Line, ListPage, PageEvent, Placed, Spans, key};
use crate::pr_view::{error_text, moment};

const STATES: [Choice<PrListState>; 3] = [
    ("All", IconName::Layers, PrListState::All),
    ("Open", IconName::CircleDot, PrListState::Open),
    ("Closed", IconName::CircleCheck, PrListState::Closed),
];

const WHO: [Choice<IssueWho>; 4] = [
    ("All", IconName::Layers, IssueWho::All),
    ("Assigned", IconName::UserRound, IssueWho::Assigned),
    ("Authored", IconName::PenLine, IssueWho::Authored),
    ("Mentioned", IconName::AtSign, IssueWho::Mentioned),
];

const SORTS: [Choice<bool>; 2] = [
    ("Recently updated", IconName::Clock, false),
    ("Newest", IconName::CalendarArrowDown, true),
];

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
pub enum IssueKey {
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
    pub(super) fn row_name(&self) -> String {
        match &self.of {
            IssueSource::Repository(repo, issue) => format!("{}#{}", repo.slug(), issue.number),
            IssueSource::Tracker(issue) => format!("{}:{}", self.group(), issue.key),
        }
    }

    /// The heading it goes under: the tracker and its server, as in T3 Code.
    fn group(&self) -> String {
        format!("{} \u{b7} {}", self.tracker(), self.host())
    }

    fn tracker(&self) -> &'static str {
        match &self.of {
            IssueSource::Repository(repo, _) => host_name(repo.host),
            IssueSource::Tracker(issue) => issue.kind.name(),
        }
    }

    /// The repository, or the project whose tracker it is in.
    pub(super) fn place(&self) -> &str {
        match &self.of {
            IssueSource::Repository(repo, _) => &repo.path,
            IssueSource::Tracker(_) => &self.source.project_name,
        }
    }

    fn facts(&self) -> &IssueFacts {
        match &self.of {
            IssueSource::Repository(_, issue) => &issue.facts,
            IssueSource::Tracker(issue) => &issue.facts,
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
                let mut found =
                    perihelion_git::list_issues_in(&folder, &of, state, &query, &filter, limit)
                        .map_err(error_text)?;
                let numbers: Vec<u64> = found.iter().map(|issue| issue.number).collect();
                // The list reads without them.
                match perihelion_git::issue_comment_counts(&folder, &of, &numbers) {
                    Ok(counts) => found.iter_mut().for_each(|issue| {
                        if let Some(count) = counts.get(&issue.number) {
                            issue.facts.comments = *count;
                        }
                    }),
                    Err(error) => log::warn!("couldn't count the comments of the list: {error}"),
                }
                Ok(found)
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

    /// The headings on screen, by name, and under each the rows in the chosen order.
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
        // Each repository's rows came in order; those of several are put together.
        for rows in groups.values_mut() {
            rows.sort_by_cached_key(|&at| {
                let facts = self.issues[at].facts();
                Reverse(moment(match filter.newest {
                    true => &facts.created_at,
                    false => &facts.updated_at,
                }))
            });
        }
        groups
    }

    pub(super) fn render_issue_rows(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let groups = self.issue_groups();
        let rows = groups.values().flatten();
        let places: HashSet<&str> = rows.map(|&at| self.issues[at].place()).collect();
        self.spans = Spans {
            // The headings say it.
            hosts: false,
            places: places.len() > 1,
        };
        let mut lines = Vec::new();
        if groups.is_empty() {
            let narrowed = self.issue_filter
                != IssueListFilter {
                    newest: self.issue_filter.newest,
                    ..IssueListFilter::default()
                };
            lines.push(self.no_rows(narrowed));
        }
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

    /// The icon, the name and what else the heading `label` says: its host and projects.
    pub(super) fn issue_heading(&self, label: &str) -> (IconName, String, String) {
        let first = self.issues.iter().find(|entry| entry.group() == label);
        let Some(entry) = first else {
            return (IconName::CircleDot, label.to_string(), String::new());
        };
        let icon = match &entry.of {
            IssueSource::Repository(repo, _) => host_icon(repo.host),
            IssueSource::Tracker(_) => IconName::Ticket,
        };
        let projects: HashSet<&ProjectId> = self
            .issues
            .iter()
            .filter(|entry| entry.group() == label)
            .map(|entry| &entry.source.project)
            .collect();
        let projects = match projects.len() {
            1 => "1 project".to_string(),
            n => format!("{n} projects"),
        };
        (
            icon,
            entry.tracker().to_string(),
            format!("\u{b7} {} \u{b7} {projects}", entry.host()),
        )
    }

    pub(super) fn start_from(&mut self, at: usize, cx: &mut Context<Self>) {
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
        self.open_tab(source, Opened::Issue(key), window, cx);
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
        self.open_tab(source, Opened::NewIssue(project.clone()), window, cx);
    }

    fn new_issue_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut projects: Vec<(ProjectId, String)> = self
            .sources
            .iter()
            .map(|source| (source.project.clone(), source.project_name.clone()))
            .collect();
        projects.dedup();
        let button = bar_button("issue-new")
            .icon(IconName::Plus)
            .accessibility_label("New issue");
        let button = if self.width < SEARCH_ALONE_W {
            // No room for the words beside the other menus.
            button.px_0().w(px(32.)).tooltip("New issue")
        } else {
            button.label("New issue")
        };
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
        let owner = cx.entity().downgrade();
        let sort_owner = owner.clone();
        // A project that is gone has no row to bring it back with.
        let mut current = filter.clone();
        current.hidden_projects.retain(|id| {
            let listed = |source: &PageSource| source.project.as_str() == id;
            self.sources.iter().any(listed)
        });
        let count = usize::from(filter.state != PrListState::Open)
            + usize::from(filter.who != IssueWho::All)
            + usize::from(filter.assignee.is_some())
            + filter.labels.len()
            + usize::from(filter.host.is_some())
            + usize::from(!current.hidden_projects.is_empty());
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
        let facets = std::rc::Rc::new((labels, people, projects));
        let note = github_only(filter).then_some(
            "Only GitHub can list the issues you wrote or were mentioned in, so GitLab, Linear \
             and Jira are left out.",
        );
        let menus = vec![
            sort_button("issue-sort", SORTS[usize::from(newest)].0)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    choose(
                        menu,
                        &sort_owner,
                        &options(&SORTS),
                        &newest,
                        |this, v, cx| this.narrow_issues(cx, |filter| filter.newest = v),
                    )
                })
                .into_any_element(),
            filters_button("issue-filters", count, cx)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
                    issue_filter_menu(menu, &owner, &current, &facets, window, cx)
                })
                .into_any_element(),
            self.views_button(cx).into_any_element(),
            self.host_menu(
                hosts,
                filter.host.clone(),
                |this, host, cx| this.narrow_issues(cx, |filter| filter.host = host),
                cx,
            ),
            self.new_issue_button(cx),
        ];
        self.bar(menus, note, cx)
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

type Facets = (Vec<String>, Vec<String>, Vec<(String, String)>);

fn issue_filter_menu(
    menu: PopupMenu,
    owner: &WeakEntity<ListPage>,
    current: &IssueListFilter,
    facets: &std::rc::Rc<Facets>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let state = pick_one(owner, "State", &STATES, current.state, |this, v, cx| {
        this.narrow_issues(cx, |filter| filter.state = v)
    });
    let who = pick_one(owner, "Involvement", &WHO, current.who, |this, v, cx| {
        this.narrow_issues(cx, |filter| filter.who = v)
    });
    let menu = who(state(menu, window, cx), window, cx);
    let (o, now, f) = (owner.clone(), current.labels.clone(), facets.clone());
    let said = said_list("Labels", &now);
    let menu = menu.separator().submenu_with_icon(
        Some(Icon::new(IconName::Tag)),
        said,
        window,
        cx,
        move |menu, _, _| {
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
        },
    );
    let (o, now, f) = (owner.clone(), current.assignee.clone(), facets.clone());
    let menu = menu.submenu_with_icon(
        Some(Icon::new(IconName::UserRound)),
        said_value("Assignee", now.as_deref().unwrap_or("Anyone")),
        window,
        cx,
        move |menu, _, _| {
            let list = named(
                "Anyone",
                &IconName::UserRound,
                f.1.iter().cloned(),
                now.as_ref(),
            );
            let menu = menu.scrollable(true).max_h(px(320.));
            choose(menu, &o, &list, &now, |this, v, cx| {
                this.narrow_issues(cx, |filter| filter.assignee = v)
            })
        },
    );
    let (o, hidden, f) = (
        owner.clone(),
        current.hidden_projects.clone(),
        facets.clone(),
    );
    let said = match hidden.len() {
        0 => said_value("Projects", "All projects"),
        n => said_value("Projects", &format!("{n} hidden")),
    };
    menu.separator().submenu_with_icon(
        Some(Icon::new(IconName::FolderGit2)),
        said,
        window,
        cx,
        move |menu, _, _| {
            f.2.iter()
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
        },
    )
}
