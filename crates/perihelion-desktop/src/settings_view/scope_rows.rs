//! The rows that can differ per project: where each value comes from, what a
//! picked project writes, and resetting it. As in T3 Code.

use std::cell::RefCell;

use super::*;
use crate::workspace::project_overrides::MERGE_METHODS;
use gpui_kit::component::popover::Popover;
use perihelion_engine::{
    CleanupRules, InheritedDefaults, KeepWhen, ProjectCleanup, ProjectDefaults, Source, Submodules,
};

const CLEANUP_MODE: &str = "Automatic worktree cleanup";

/// A row a project can have its own value for.
#[derive(Clone, Copy)]
pub(super) struct Field {
    title: &'static str,
    /// Whether the project has its own value.
    has: fn(&ProjectDefaults) -> bool,
    clear: fn(&mut ProjectDefaults),
    /// The value as these settings have it.
    show: fn(&AppSettings) -> String,
    /// What shows when neither the project nor Settings says anything, where
    /// it is not what the default settings show.
    built_in: Option<&'static str>,
    /// What the repository's `perihelion.json` says, when it decides.
    file: fn(&InheritedDefaults) -> Option<String>,
}

fn on_off(on: bool) -> String {
    if on { "On" } else { "Off" }.to_owned()
}

fn env(worktree: bool) -> &'static str {
    if worktree {
        "New worktree"
    } else {
        "Local checkout"
    }
}

fn days(days: Option<u32>) -> String {
    match days {
        None => "Off".to_owned(),
        Some(1) => "1 day".to_owned(),
        Some(n) => format!("{n} days"),
    }
}

fn no_file(_: &InheritedDefaults) -> Option<String> {
    None
}

macro_rules! field {
    ($title:expr, $own:ident, $show:expr) => {
        Field {
            title: $title,
            has: |own| own.$own.is_some(),
            clear: |own| own.$own = None,
            show: $show,
            built_in: None,
            file: no_file,
        }
    };
}

const FIELDS: [Field; 15] = [
    field!("Add action", actions, |s| match s.project_actions.len() {
        0 => "None".to_owned(),
        1 => "1 action".to_owned(),
        n => format!("{n} actions"),
    }),
    Field {
        built_in: Some("New worktree"),
        file: |d| {
            (d.new_worktree.source == Source::ProjectFile)
                .then(|| env(d.new_worktree.value).to_owned())
        },
        ..field!("New threads", new_worktree, |s| s
            .default_worktree
            .map_or("Default", env)
            .to_owned())
    },
    field!("Permissions", runtime_mode, |s| s
        .runtime_mode
        .label()
        .to_owned()),
    field!("Start from remote", start_from_remote, |s| on_off(
        s.start_worktree_from_remote
    )),
    Field {
        built_in: Some("Recursive"),
        file: |d| {
            (d.submodules.source == Source::ProjectFile)
                .then(|| d.submodules.value.label().to_owned())
        },
        ..field!("Submodules", submodules, |s| s
            .worktree_submodules
            .map_or("Default", Submodules::label)
            .to_owned())
    },
    field!("Automatically pull", auto_pull, |s| on_off(s.auto_pull)),
    field!("Default merge method", merge_method, |s| {
        (MERGE_METHODS.iter())
            .find(|(_, name)| *name == s.merge_method)
            .map_or("Last selected", |(label, _)| label)
            .to_owned()
    }),
    field!("Agent browser access", agent_browser_access, |s| on_off(
        s.agent_browser_access
    )),
    field!(CLEANUP_MODE, cleanup, |s| {
        let off = CleanupRules {
            artifacts_after_days: s.cleanup.artifacts_after_days,
            logs_after_days: s.cleanup.logs_after_days,
            ..CleanupRules::default()
        };
        if s.cleanup == off { "Off" } else { "Custom" }.to_owned()
    }),
    field!(
        "Delete worktrees with deleted threads",
        cleanup,
        |s| on_off(s.cleanup.worktree_on_delete)
    ),
    field!("Delete merged worktrees", cleanup, |s| on_off(
        s.cleanup.worktree_on_merge
    )),
    field!("Delete inactive worktrees", cleanup, |s| days(
        s.cleanup.worktree_after_days
    )),
    field!("Delete settled worktrees", cleanup, |s| days(
        s.cleanup.worktree_settled_after_days
    )),
    field!("Delete unchanged worktrees", cleanup, |s| on_off(
        s.cleanup.worktree_unchanged
    )),
    field!("Keep worktrees with local changes", cleanup, |s| {
        match s.cleanup.keep_when {
            KeepWhen::AnyLocalFiles => "Any local files",
            KeepWhen::UncommittedChanges => "Uncommitted changes",
        }
        .to_owned()
    }),
];

/// `global` as a chat of the project that has `own` sees it.
pub(super) fn overlay(global: &AppSettings, own: &ProjectDefaults) -> AppSettings {
    let mut s = global.clone();
    if let Some(mode) = own.runtime_mode {
        s.runtime_mode = mode;
    }
    if own.new_worktree.is_some() {
        s.default_worktree = own.new_worktree;
    }
    if own.submodules.is_some() {
        s.worktree_submodules = own.submodules;
    }
    if let Some(on) = own.start_from_remote {
        s.start_worktree_from_remote = on;
    }
    if let Some(on) = own.auto_pull {
        s.auto_pull = on;
    }
    if let Some(actions) = &own.actions {
        s.project_actions.clone_from(actions);
    }
    if let Some(method) = &own.merge_method {
        s.merge_method.clone_from(method);
    }
    if let Some(on) = own.agent_browser_access {
        s.agent_browser_access = on;
    }
    if let Some(cleanup) = own.cleanup {
        let rules = match cleanup {
            ProjectCleanup::Off => CleanupRules::default(),
            ProjectCleanup::Custom(rules) => rules,
        };
        // Captures and logs belong to the computer.
        s.cleanup = CleanupRules {
            artifacts_after_days: s.cleanup.artifacts_after_days,
            logs_after_days: s.cleanup.logs_after_days,
            ..rules
        };
    }
    s
}

/// Makes what changed between `before` and `after` the project's own values.
/// `false` when nothing a project can have changed.
fn record(before: &AppSettings, after: &AppSettings, own: &mut ProjectDefaults) -> bool {
    let was = own.clone();
    macro_rules! changed {
        ($setting:ident, $own:ident, $value:expr) => {
            if before.$setting != after.$setting {
                own.$own = $value;
            }
        };
    }
    changed!(runtime_mode, runtime_mode, Some(after.runtime_mode));
    changed!(default_worktree, new_worktree, after.default_worktree);
    changed!(worktree_submodules, submodules, after.worktree_submodules);
    changed!(
        start_worktree_from_remote,
        start_from_remote,
        Some(after.start_worktree_from_remote)
    );
    changed!(auto_pull, auto_pull, Some(after.auto_pull));
    changed!(merge_method, merge_method, Some(after.merge_method.clone()));
    changed!(
        agent_browser_access,
        agent_browser_access,
        Some(after.agent_browser_access)
    );
    changed!(
        project_actions,
        actions,
        Some(after.project_actions.clone())
    );
    changed!(
        cleanup,
        cleanup,
        Some(ProjectCleanup::Custom(after.cleanup))
    );
    *own != was
}

/// What the rows of the open page show beside their titles.
#[derive(Default)]
pub(super) struct Marks {
    /// A project is picked, so the rows without a mark are read only.
    project: bool,
    own: RefCell<HashMap<&'static str, AnyElement>>,
    /// The rows whose control is already drawn disabled.
    disabled: RefCell<HashSet<&'static str>>,
}

/// What a row shows where Settings has one project or all of them.
pub(super) struct Row {
    pub(super) beside: Option<AnyElement>,
    pub(super) control: AnyElement,
    pub(super) note: Option<&'static str>,
}

pub(super) fn row(look: &Look, title: &'static str, control: AnyElement) -> Row {
    let mut row = Row {
        beside: None,
        control,
        note: None,
    };
    let Some(marks) = &look.marks else {
        return row;
    };
    row.beside = marks.own.borrow_mut().remove(title);
    if marks.project && row.beside.is_none() {
        row.note = Some("Same for all projects.");
        if !marks.disabled.borrow().contains(title) {
            row.control = div()
                .text_xs()
                .text_color(look.muted)
                .child("All projects")
                .into_any_element();
        }
    }
    row
}

impl SettingsView {
    /// Whether the row titled `title` cannot be changed for the picked project.
    pub(super) fn read_only(&self, title: &'static str) -> bool {
        let read_only = self.scoped().is_some()
            && (self.scope_name().is_none() || !FIELDS.iter().any(|f| f.title == title));
        if read_only && let Some(marks) = &self.scope.marks {
            marks.disabled.borrow_mut().insert(title);
        }
        read_only
    }

    /// The settings as the picked project has them; `None` without one.
    pub(super) fn scoped_settings(&self) -> Option<AppSettings> {
        let own = self.engine.project_defaults(self.scoped()?).ok()?;
        Some(overlay(&self.settings, &own))
    }

    /// Writes what `change` does to the settings as the project's own values.
    pub(super) fn set_for_project(
        &mut self,
        project: &ProjectId,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut AppSettings),
    ) {
        let settings = self.settings.clone();
        let mut refused = false;
        self.edit_project(project, cx, |own| {
            let before = overlay(&settings, own);
            let mut after = before.clone();
            change(&mut after);
            refused = !record(&before, &after, own) && before != after;
        });
        if refused {
            self.refused_write = true;
            self.notice = Some("Pick All projects to change this for every project.".into());
        }
    }

    /// Changes what `project` has of its own. A project that is gone keeps
    /// nothing, and nothing goes to the others.
    pub(super) fn edit_project(
        &mut self,
        project: &ProjectId,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut ProjectDefaults),
    ) {
        let saved = self.engine.project_defaults(project).and_then(|mut own| {
            change(&mut own);
            self.engine.save_project_defaults(project, &own)
        });
        self.notice = saved
            .err()
            .map(|error| format!("Couldn't save the project's settings: {error}").into());
        cx.notify();
    }

    /// The layers icon and "Reset" of every row, for the page about to draw.
    pub(super) fn row_marks(&self, cx: &mut Context<Self>) -> Option<Rc<Marks>> {
        if !self.tab.per_project() {
            return None;
        }
        let project = self.scoped().cloned();
        let marks = Marks {
            project: project.is_some(),
            ..Marks::default()
        };
        if project.is_some() && self.scope_name().is_none() {
            return Some(Rc::new(marks));
        }
        let own = project
            .as_ref()
            .and_then(|id| self.engine.project_defaults(id).ok());
        for field in FIELDS {
            let has_own = own.as_ref().is_some_and(|own| (field.has)(own));
            let reset = project.clone().filter(|_| has_own).map(|id| {
                Button::new(SharedString::from(format!("reset-{}", field.title)))
                    .ghost()
                    .small()
                    .label("Reset")
                    .accessibility_label(format!("Reset {}", field.title))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit_project(&id, cx, field.clear);
                    }))
            });
            let mark = h_flex()
                .gap_1()
                .items_center()
                .child(self.layers(field, project.clone(), cx))
                .children(reset)
                .into_any_element();
            marks.own.borrow_mut().insert(field.title, mark);
        }
        Some(Rc::new(marks))
    }

    /// The icon that opens where a row's value comes from.
    fn layers(&self, field: Field, project: Option<ProjectId>, cx: &mut Context<Self>) -> Popover {
        let (engine, view) = (self.engine.clone(), cx.weak_entity());
        // Not `self.settings`, which shows the project's values while drawing.
        let global = self.saved_settings.clone();
        let about = format!("Show where the value of {} comes from", field.title);
        Popover::new(SharedString::from(format!("layers-{}", field.title)))
            .trigger(
                Button::new(SharedString::from(format!("from-{}", field.title)))
                    .ghost()
                    .small()
                    .icon(IconName::Layers)
                    .accessibility_label(about.clone())
                    .tooltip(about),
            )
            .content(move |_, _, cx| {
                layers_menu(&engine, &global, field, project.as_ref(), view.clone(), cx)
            })
    }
}

/// The value at each level and which one wins, then the projects with their own.
fn layers_menu(
    engine: &Engine,
    global: &AppSettings,
    field: Field,
    project: Option<&ProjectId>,
    view: gpui_kit::WeakEntity<SettingsView>,
    cx: &App,
) -> AnyElement {
    let look = Look::new(cx);
    let built_in = AppSettings::default();
    let overriding: Vec<(ProjectId, String, String)> = (engine.projects().unwrap_or_default())
        .into_iter()
        .filter_map(|project| {
            let own = engine.project_defaults(&project.id).ok()?;
            (field.has)(&own).then(|| {
                let value = (field.show)(&overlay(&built_in, &own));
                (project.id, project.name, value)
            })
        })
        .collect();
    let mut layers = Vec::new();
    if let Some(project) = project {
        let own = overriding.iter().find(|(id, ..)| id == project);
        layers.push(("This project", own.map(|(.., value)| value.clone())));
    }
    let set = Some((field.show)(global)).filter(|value| *value != (field.show)(&built_in));
    layers.push(("Settings", set));
    if let Some(project) = project {
        let file = engine.inherited_defaults(project).ok();
        if let Some(value) = file.as_ref().and_then(field.file) {
            layers.push(("perihelion.json", Some(value)));
        }
    }
    let built_in = (field.built_in.map(str::to_owned)).unwrap_or_else(|| (field.show)(&built_in));
    layers.push(("Built-in", Some(built_in)));
    let winner = layers.iter().position(|(_, value)| value.is_some());
    let line = |name: &str, value: String, wins: bool| {
        h_flex()
            .px_2()
            .py_1()
            .gap_3()
            .rounded_md()
            .when(wins, |line| line.bg(look.active))
            .child(div().flex_1().min_w_0().truncate().child(name.to_owned()))
            .child(div().text_color(look.muted).child(value))
            .when(wins, |line| line.child(Icon::new(IconName::Check).xsmall()))
    };
    let chain = layers.into_iter().enumerate().map(|(ix, (name, value))| {
        let value = value.unwrap_or_else(|| "Inherits".into());
        line(name, value, winner == Some(ix))
    });
    let others = (!overriding.is_empty()).then(|| {
        let ids: Vec<ProjectId> = overriding.iter().map(|(id, ..)| id.clone()).collect();
        let (engine, owner) = (engine.clone(), view.clone());
        let reset_all = Button::new("layers-reset-all")
            .link()
            .xsmall()
            .label(if ids.len() == 1 {
                "Reset it"
            } else {
                "Reset all"
            })
            .on_click(move |_, _, cx| {
                let _ = owner.update(cx, |this, cx| {
                    for id in &ids {
                        let saved = engine.project_defaults(id).and_then(|mut own| {
                            (field.clear)(&mut own);
                            engine.save_project_defaults(id, &own)
                        });
                        if let Err(error) = saved {
                            this.notice = Some(error.to_string().into());
                        }
                    }
                    cx.notify();
                });
            });
        v_flex()
            .pt_2()
            .border_t_1()
            .border_color(look.border)
            .child(
                h_flex()
                    .px_2()
                    .justify_between()
                    .text_xs()
                    .text_color(look.muted)
                    .child("Overridden by")
                    .child(reset_all),
            )
            .children(overriding.iter().map(|(id, name, value)| {
                let (id, owner) = (id.clone(), view.clone());
                h_flex()
                    .px_2()
                    .gap_3()
                    .child(
                        h_flex().flex_1().min_w_0().child(
                            Button::new(SharedString::from(format!("layers-open-{id}")))
                                .link()
                                .xsmall()
                                .label(name.clone())
                                .on_click(move |_, window, cx| {
                                    let _ = owner.update(cx, |this, cx| {
                                        this.set_scope(Some(id.clone()), window, cx);
                                    });
                                }),
                        ),
                    )
                    .child(div().text_color(look.muted).child(value.clone()))
            }))
    });
    v_flex()
        .w(px(288.))
        .gap_2()
        .text_sm()
        .child(v_flex().children(chain))
        .children(others)
        .into_any_element()
}

impl SettingsView {
    /// "Automatic worktree cleanup" of the picked project, above its rules.
    pub(super) fn project_cleanup_row(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let project = self.scoped()?;
        let own = self.engine.project_defaults(project).ok()?.cleanup;
        let custom = match own {
            Some(ProjectCleanup::Custom(rules)) => rules,
            _ => self.settings.cleanup,
        };
        let control = self.pick(
            "project-cleanup-mode",
            CLEANUP_MODE,
            vec![
                ("Inherit".into(), None),
                ("Off".into(), Some(ProjectCleanup::Off)),
                ("Custom".into(), Some(ProjectCleanup::Custom(custom))),
            ],
            own,
            |this, value, _, cx| {
                if let Some(project) = this.scoped().cloned() {
                    this.edit_project(&project, cx, |own| own.cleanup = value);
                }
            },
            cx,
        );
        Some(setting_row(
            look,
            CLEANUP_MODE,
            Some("Follow Settings, turn it off for this project, or set its own rules.".into()),
            control,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, size, test::TestWindowExt as _};

    #[test]
    fn only_what_changed_becomes_the_projects_own_and_reset_inherits_again() {
        let global = AppSettings {
            auto_pull: true,
            ..AppSettings::default()
        };
        let mut own = ProjectDefaults::default();
        let before = overlay(&global, &own);
        let mut after = before.clone();
        after.auto_pull = false;
        after.cleanup.worktree_on_merge = true;
        assert!(record(&before, &after, &mut own));
        assert_eq!(own.auto_pull, Some(false));
        assert_eq!(own.new_worktree, None);
        assert!(overlay(&global, &own).cleanup.worktree_on_merge);
        for field in FIELDS {
            (field.clear)(&mut own);
        }
        assert_eq!(own, ProjectDefaults::default());
        // A setting all projects share is not recorded.
        after = global.clone();
        after.suggest_next_prompt = !after.suggest_next_prompt;
        assert!(!record(&global, &after, &mut own));
    }

    #[gpui_kit::test]
    fn a_picked_project_writes_its_own_value_and_no_other(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&data.path().join("data")).unwrap();
        let [a, b] = ["a", "b"].map(|name| {
            let dir = data.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            engine.add_project(&dir).unwrap().id
        });
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(size(px(1200.), px(900.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.select_tab(SettingsTab::SourceControl, window, cx);
                view.set_scope(Some(a.clone()), window, cx);
            });
            window.render_frame(app);
            window.click("auto-pull", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(engine.project_defaults(&a).unwrap().auto_pull, Some(true));
        assert_eq!(engine.project_defaults(&b).unwrap().auto_pull, None);
        assert!(!engine.settings().unwrap().auto_pull);
        cx.update_window(window.into(), |_, window, app| {
            window.render_frame(app);
            // Drawing left the shared settings as they were.
            assert!(!view.read(app).settings.auto_pull);
            window.click("reset-Automatically pull", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(engine.project_defaults(&a).unwrap().auto_pull, None);
    }
}
