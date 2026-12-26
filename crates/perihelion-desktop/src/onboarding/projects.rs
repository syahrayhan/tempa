//! The Projects section of the Welcome page: find the folders the agents'
//! histories name, pick some, import them. Nothing is read before "Find my
//! projects"; the engine only reads those files.

use std::collections::HashSet;

use gpui_kit::component::checkbox::Checkbox;
use perihelion_core::now_ms;
use perihelion_engine::{FoundProject, HistoryScan, HistorySource, ImportReport, UsageProvider};

use super::*;

#[derive(Default)]
pub(super) enum Projects {
    #[default]
    Idle,
    Scanning,
    Failed(String),
    Found(Found),
    Importing {
        done: usize,
        total: usize,
    },
    Done(ImportReport),
}

pub(super) struct Found {
    scan: HistoryScan,
    pub(super) selected: HashSet<PathBuf>,
    review: bool,
    other: bool,
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// "Claude Code, Codex, and Pi".
fn sources_label(sources: &[HistorySource]) -> String {
    let names: Vec<&str> = sources.iter().map(|source| source.label()).collect();
    match names.as_slice() {
        [] => "agent".to_owned(),
        [one] => (*one).to_owned(),
        [one, two] => format!("{one} and {two}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

fn found_in(scan: &HistoryScan) -> String {
    let sources: Vec<HistorySource> = HistorySource::ALL
        .into_iter()
        .filter(|source| scan.projects.iter().any(|p| p.sources.contains(source)))
        .collect();
    sources_label(&sources)
}

/// What the header checkbox selects when nothing is: the recent projects,
/// else the new ones, else all.
fn usual_selection(projects: &[FoundProject]) -> HashSet<PathBuf> {
    let pick = |keep: fn(&FoundProject) -> bool| -> HashSet<PathBuf> {
        projects
            .iter()
            .filter(|p| keep(p))
            .map(|p| p.path.clone())
            .collect()
    };
    let recent = pick(|p| p.preselected);
    if !recent.is_empty() {
        return recent;
    }
    let new = pick(|p| !p.added);
    if !new.is_empty() {
        return new;
    }
    pick(|_| true)
}

/// The lines of the result, what was left out included.
pub(super) fn report_lines(report: &ImportReport) -> Vec<String> {
    let mut lines = vec![format!(
        "Imported {} from {}.",
        plural(report.threads, "thread", "threads"),
        plural(report.projects, "project", "projects"),
    )];
    if report.already > 0 {
        lines.push(format!(
            "{} already here.",
            plural(report.already, "thread was", "threads were")
        ));
    }
    if !report.left_out.is_empty() {
        lines.push("Some history was not imported:".to_owned());
        lines.extend(report.left_out.iter().map(|(why, count)| {
            format!(
                "{}: {}",
                plural(*count, "conversation", "conversations"),
                why.describe()
            )
        }));
    }
    if report.shortened > 0 {
        lines.push(format!(
            "{} shortened to the first request and the latest messages.",
            plural(
                report.shortened,
                "long conversation was",
                "long conversations were"
            )
        ));
    }
    lines.extend(report.failed.iter().cloned());
    lines
}

impl OnboardingView {
    /// How many projects the footer button would import.
    pub(super) fn selected_projects(&self) -> usize {
        match &self.projects {
            Projects::Found(found) => found.selected.len(),
            _ => 0,
        }
    }

    pub(super) fn importing(&self) -> bool {
        matches!(self.projects, Projects::Importing { .. })
    }

    /// Lets Usage read the agents it was not asked about yet, as the box says.
    fn allow_usage(&mut self, cx: &mut Context<Self>) {
        let added = [
            UsageProvider::Pi,
            UsageProvider::Copilot,
            UsageProvider::Muse,
            UsageProvider::Cursor,
        ]
        .into_iter()
        .filter(|provider| provider.offered(&self.agents));
        for provider in [UsageProvider::Claude, UsageProvider::Codex]
            .into_iter()
            .chain(added)
            .collect::<Vec<_>>()
        {
            let asked = self.engine.settings().map_or(true, |settings| {
                settings.usage.access.contains_key(provider.id())
            });
            if !asked {
                let result = self.engine.set_agent_usage_access(provider, true);
                self.publish_settings(result, cx);
            }
        }
    }

    pub(super) fn find_projects(&mut self, cx: &mut Context<Self>) {
        let Some(home) = self.computer.home.clone() else {
            self.projects = Projects::Failed("there is no home folder".to_owned());
            cx.notify();
            return;
        };
        if self.include_usage {
            self.allow_usage(cx);
        }
        self.projects = Projects::Scanning;
        let engine = self.engine.clone();
        let var = self.computer.var.clone();
        let job = cx.background_spawn(async move {
            let homes = engine.history_homes(&home, &|name| var(name))?;
            engine.scan_histories(&homes, now_ms())
        });
        cx.spawn(async move |this, cx| {
            let outcome = job.await;
            let _ = this.update(cx, |this, cx| {
                this.projects = match outcome {
                    Ok(scan) => Projects::Found(Found {
                        selected: scan
                            .projects
                            .iter()
                            .filter(|p| p.preselected)
                            .map(|p| p.path.clone())
                            .collect(),
                        scan,
                        review: false,
                        other: false,
                    }),
                    Err(error) => Projects::Failed(error.to_string()),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn import_selected(&mut self, cx: &mut Context<Self>) {
        let Projects::Found(found) = &self.projects else {
            return;
        };
        let picked: Vec<FoundProject> = found
            .scan
            .projects
            .iter()
            .filter(|p| found.selected.contains(&p.path))
            .cloned()
            .collect();
        if picked.is_empty() {
            return;
        }
        let total = picked.len();
        self.projects = Projects::Importing { done: 0, total };
        let engine = self.engine.clone();
        let (said, progress) = async_channel::unbounded();
        let job = cx.background_spawn(async move {
            engine.import_histories(&picked, now_ms(), &mut |done| {
                let _ = said.try_send(done);
            })
        });
        cx.spawn(async move |this, cx| {
            while let Ok(done) = progress.recv().await {
                let _ = this.update(cx, |this, cx| {
                    this.projects = Projects::Importing { done, total };
                    cx.notify();
                });
            }
            let outcome = job.await;
            let _ = this.update(cx, |this, cx| {
                this.projects = match outcome {
                    Ok(report) => Projects::Done(report),
                    Err(error) => Projects::Failed(error.to_string()),
                };
                cx.emit(OnboardingEvent::ProjectsImported);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_projects(
        &self,
        ready: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &self.projects {
            Projects::Idle if !ready => {
                muted(look, "Projects · after your first agent is ready").into_any_element()
            }
            Projects::Idle => self.render_find(look, cx),
            Projects::Scanning => muted(
                look,
                format!(
                    "Looking for projects in your {} history…",
                    sources_label(&HistorySource::ALL)
                ),
            )
            .into_any_element(),
            Projects::Failed(error) => h_flex()
                .gap_3()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(look.error)
                        .child(format!("Could not check projects. {error}")),
                )
                .child(
                    Button::new("welcome-retry")
                        .outline()
                        .small()
                        .label("Retry")
                        .on_click(cx.listener(|this, _, _, cx| this.find_projects(cx))),
                )
                .into_any_element(),
            Projects::Found(found) => self.render_found(found, look, cx),
            Projects::Importing { done, total } => {
                muted(look, format!("Importing {done} of {total} projects…")).into_any_element()
            }
            Projects::Done(report) => v_flex()
                .gap_1()
                .children(
                    report_lines(report)
                        .into_iter()
                        .map(|line| div().text_sm().child(line)),
                )
                .into_any_element(),
        }
    }

    fn render_find(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap_2()
            .child(card(
                look,
                vec![row(
                    look,
                    IconName::FolderOpen,
                    "Bring in your projects",
                    format!(
                        "Perihelion can read your {} session history to find the folders you worked in, and their git remotes.",
                        sources_label(&HistorySource::ALL)
                    ),
                    Button::new("welcome-find")
                        .outline()
                        .small()
                        .label("Find my projects")
                        .on_click(cx.listener(|this, _, _, cx| this.find_projects(cx))),
                )],
            ))
            .child(
                Checkbox::new("welcome-usage")
                    .checked(self.include_usage)
                    .label("Also show my usage stats from these agents, which can read their sign-in to check limits")
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.include_usage = *on;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn render_found(&self, found: &Found, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let scan = &found.scan;
        let truncated = scan.truncated.then(|| {
            div()
                .text_xs()
                .text_color(look.warning)
                .child("Scan limit reached. Some projects or conversations may be missing.")
        });
        if scan.projects.is_empty() {
            return v_flex()
                .gap_2()
                .child(muted(
                    look,
                    format!(
                        "No projects found in your {} history.",
                        sources_label(&HistorySource::ALL)
                    ),
                ))
                .children(truncated)
                .into_any_element();
        }
        let count = found.selected.len();
        let title = match count {
            0 => "Import projects and their threads".to_owned(),
            1 => "Import 1 project and its threads".to_owned(),
            n => format!("Import {n} projects and their threads"),
        };
        let header = h_flex()
            .gap_3()
            .items_center()
            .child(
                Checkbox::new("welcome-import-all")
                    .checked(count > 0)
                    .accessibility_label(title.clone())
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        if let Projects::Found(found) = &mut this.projects {
                            found.selected = if *on {
                                usual_selection(&found.scan.projects)
                            } else {
                                HashSet::new()
                            };
                        }
                        cx.notify();
                    })),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().font_medium().child(title))
                    .child(muted(look, format!("From your {} history", found_in(scan)))),
            )
            .child(
                Button::new("welcome-review")
                    .ghost()
                    .small()
                    .aria_expanded(found.review)
                    .label(if found.review {
                        "Hide".to_owned()
                    } else {
                        format!("Review all {}", scan.projects.len())
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Projects::Found(found) = &mut this.projects {
                            found.review = !found.review;
                        }
                        cx.notify();
                    })),
            );
        let list = found.review.then(|| self.render_review(found, look, cx));
        v_flex()
            .gap_2()
            .child(header)
            .children(list)
            .children(truncated)
            .into_any_element()
    }

    fn render_review(&self, found: &Found, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let projects = &found.scan.projects;
        let select = |id: &'static str, label: &'static str, all: bool| {
            Button::new(id)
                .ghost()
                .xsmall()
                .label(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Projects::Found(found) = &mut this.projects {
                        found.selected = found
                            .scan
                            .projects
                            .iter()
                            .filter(|_| all)
                            .map(|p| p.path.clone())
                            .collect();
                    }
                    cx.notify();
                }))
        };
        let bar = h_flex()
            .gap_2()
            .items_center()
            .child(
                muted(
                    look,
                    format!("{} of {} selected", found.selected.len(), projects.len()),
                )
                .flex_1(),
            )
            .child(select("welcome-select-all", "Select all", true))
            .child(select("welcome-select-none", "Select none", false));
        let now = now_ms();
        let line = |ix: usize, project: &FoundProject, cx: &mut Context<Self>| {
            let path = project.path.clone();
            let sources: Vec<&str> = project.sources.iter().map(|s| s.label()).collect();
            let age = crate::review_view::relative_age(
                now.max(0) as u64,
                project.last_active.max(0) as u64,
            );
            h_flex()
                .px_3()
                .py_1p5()
                .gap_3()
                .items_center()
                .child(
                    Checkbox::new(("welcome-project", ix))
                        .checked(found.selected.contains(&project.path))
                        .accessibility_label(project.name.clone())
                        .on_click(cx.listener(move |this, on: &bool, _, cx| {
                            if let Projects::Found(found) = &mut this.projects {
                                if *on {
                                    found.selected.insert(path.clone());
                                } else {
                                    found.selected.remove(&path);
                                }
                            }
                            cx.notify();
                        })),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().truncate().child(project.name.clone()))
                        .child(muted(look, project.path.display().to_string()).truncate()),
                )
                .child(muted(
                    look,
                    format!(
                        "{} · {} · {age}{}",
                        sources.join(", "),
                        plural(project.sessions, "thread", "threads"),
                        if project.added { " · Added" } else { "" },
                    ),
                ))
                .into_any_element()
        };
        let mut repositories = Vec::new();
        let mut others = Vec::new();
        for (ix, project) in projects.iter().enumerate() {
            if project.git {
                repositories.push(line(ix, project, cx));
            } else if found.other {
                others.push(line(ix, project, cx));
            }
        }
        let other_count = projects.iter().filter(|p| !p.git).count();
        v_flex()
            .gap_2()
            .child(bar)
            .when(!repositories.is_empty(), |d| {
                d.child(card(look, repositories))
            })
            .when(other_count > 0, |d| {
                d.child(
                    h_flex().child(
                        Button::new("welcome-other-folders")
                            .ghost()
                            .small()
                            .aria_expanded(found.other)
                            .icon(chevron(found.other))
                            .label(format!(
                                "Other folders ({})",
                                plural(other_count, "folder", "folders")
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Projects::Found(found) = &mut this.projects {
                                    found.other = !found.other;
                                }
                                cx.notify();
                            })),
                    ),
                )
            })
            .when(!others.is_empty(), |d| d.child(card(look, others)))
            .into_any_element()
    }
}
