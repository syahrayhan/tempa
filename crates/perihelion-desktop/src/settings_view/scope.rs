//! "Applying settings for …": whether Settings edits every project or one, as
//! in T3 Code. The choice stays while Settings is open.

use super::*;
use crate::workspace::project_tile;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    combobox::{Combobox, ComboboxEvent, ComboboxState},
    searchable_list::{SearchableListItem, SearchableVec},
};
use perihelion_engine::ProjectIcon;

const ALL: &str = "All projects";

/// A line of the menu; `value` is `None` for all projects.
#[derive(Clone, PartialEq)]
struct Pick {
    value: Option<ProjectId>,
    name: SharedString,
    icon: Option<ProjectIcon>,
}

impl SearchableListItem for Pick {
    type Value = Option<ProjectId>;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(match self.value {
                Some(_) => project_tile(&self.name, self.icon.as_ref(), 16., cx).into_any_element(),
                None => Icon::new(IconName::Layers).small().into_any_element(),
            })
            .child(div().flex_1().min_w_0().truncate().child(self.name.clone()))
    }
}

pub(super) struct Scope {
    /// The picked project; `None` for all projects. A removed one stays
    /// picked, so that nothing meant for it reaches the others.
    pub(super) project: Option<ProjectId>,
    /// The layers icons of the page being drawn.
    pub(super) marks: Option<Rc<scope_rows::Marks>>,
    menu: Entity<ComboboxState<SearchableVec<Pick>>>,
    listed: Vec<Pick>,
    /// The projects are read again before the next frame, not on every one.
    pub(super) stale: bool,
    _picked: Subscription,
}

impl Scope {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let menu = cx.new(|cx| {
            ComboboxState::new(SearchableVec::new(Vec::new()), Vec::new(), window, cx)
                .searchable(true)
        });
        let picked = cx.subscribe_in(
            &menu,
            window,
            |this, _, event: &ComboboxEvent<SearchableVec<Pick>>, window, cx| {
                if let ComboboxEvent::Change(picks) = event
                    && let Some(project) = picks.first()
                {
                    this.set_scope(project.clone(), window, cx);
                }
            },
        );
        Self {
            project: None,
            marks: None,
            menu,
            listed: Vec::new(),
            stale: true,
            _picked: picked,
        }
    }
}

impl SettingsTab {
    /// Whether the page's settings can differ per project: not for the ones T3
    /// Code keeps for this computer alone.
    pub(super) fn per_project(self) -> bool {
        !matches!(
            self,
            Self::General
                | Self::Appearance
                | Self::Chat
                | Self::Diffs
                | Self::SnapShots
                | Self::Labs
                | Self::About
        )
    }
}

impl SettingsView {
    pub(super) fn set_scope(
        &mut self,
        project: Option<ProjectId>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // What the form for a server holds stays with the project it was
        // typed for.
        self.mcp.only = project.as_ref().map(ToString::to_string);
        self.scope.project = project;
        self.scope.stale = true;
        self.notice = None;
        // The skills listed are those of the picked project's folder.
        self.load_mcp_sign_ins(cx);
        cx.notify();
    }

    /// The project the open page edits; `None` when it edits all of them.
    pub(super) fn scoped(&self) -> Option<&ProjectId> {
        (self.tab.per_project())
            .then_some(self.scope.project.as_ref())
            .flatten()
    }

    /// The projects to pick from, pinned first and archived ones left out.
    fn scope_picks(&self) -> Vec<Pick> {
        let mut projects: Vec<_> = (self.engine.projects().unwrap_or_default().into_iter())
            .filter(|project| !self.engine.is_scratch_project(project))
            .map(|project| {
                let meta = self.engine.project_meta(&project.id).unwrap_or_default();
                (project, meta)
            })
            .filter(|(_, meta)| !meta.archived)
            .collect();
        projects.sort_by_key(|(_, meta)| !meta.pinned);
        std::iter::once(Pick {
            value: None,
            name: ALL.into(),
            icon: None,
        })
        .chain(projects.into_iter().map(|(project, meta)| Pick {
            value: Some(project.id),
            name: project.name.into(),
            icon: meta.icon,
        }))
        .collect()
    }

    /// Keeps the menu's lines and its choice as they are now.
    pub(super) fn sync_scope(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tab.per_project() || !std::mem::take(&mut self.scope.stale) {
            return;
        }
        let picks = self.scope_picks();
        if self.scope.listed == picks {
            return;
        }
        self.scope.listed.clone_from(&picks);
        let current = [self.scope.project.clone()];
        self.scope.menu.update(cx, |menu, cx| {
            menu.set_items(SearchableVec::new(picks), window, cx);
            menu.set_selected_values(&current, window, cx);
        });
    }

    /// The name of the picked project; `None` when it is gone.
    pub(super) fn scope_name(&self) -> Option<SharedString> {
        let picked = self.scope.project.as_ref()?;
        (self.scope.listed.iter())
            .find(|pick| pick.value.as_ref() == Some(picked))
            .map(|pick| pick.name.clone())
    }

    /// "Applying settings for [All projects]", above the pages it applies to.
    pub(super) fn scope_sentence(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.tab.per_project() {
            return None;
        }
        let name = match &self.scope.project {
            None => ALL.into(),
            Some(_) => self
                .scope_name()
                .unwrap_or_else(|| "Unavailable project".into()),
        };
        let menu = Combobox::new(&self.scope.menu)
            .w(px(240.))
            .menu_width(px(288.))
            .search_placeholder("Search projects")
            .empty(|_, cx| {
                div()
                    .py_4()
                    .text_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No matches found.")
            })
            .render_trigger(move |_, _, _| {
                div()
                    .id("settings-scope")
                    .test_support()
                    .min_w_0()
                    .truncate()
                    .child(name.clone())
            });
        Some(
            h_flex()
                .px_4()
                .gap_2()
                .items_center()
                .text_sm()
                .text_color(look.muted)
                .child("Applying settings for")
                .child(
                    div()
                        .text_color(look.fg)
                        // A project added since is in the menu that opens.
                        .capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                            this.scope.stale = true;
                            cx.notify();
                        }))
                        .child(menu),
                )
                .into_any_element(),
        )
    }

    /// The page as a picked project shows it: what cannot differ per project is
    /// read only and says so.
    pub(super) fn scoped_page(
        &self,
        sections: Sections,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Sections {
        if self.scoped().is_none() {
            return sections;
        }
        let gone = self.scope_name().is_none();
        let why = if gone {
            "This project is no longer available. Pick another one above."
        } else {
            "These settings are the same for all projects. Pick All projects above to change them."
        };
        sections
            .into_iter()
            .map(|(group, body)| {
                if !gone && rows_per_project(group) {
                    return (group, body);
                }
                if !gone && group == Group::Providers {
                    return (group, self.project_agents_section(look, cx));
                }
                if !gone && group == Group::Mcp {
                    return (group, self.project_tools_section(look, cx));
                }
                let notice = div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(look.muted)
                    .child(why)
                    .into_any_element();
                let title = group.title();
                (
                    group,
                    section_with_action(look, title, None, card(look, vec![notice])),
                )
            })
            .collect()
    }
}

/// The sections made of rows, each of which says itself whether a project can
/// change it, and the lists a picked project filters.
fn rows_per_project(group: Group) -> bool {
    matches!(
        group,
        Group::Actions
            | Group::Threads
            | Group::UsageLimits
            | Group::Settle
            | Group::Titles
            | Group::NewWorktrees
            | Group::Branches
            | Group::Cleanup
            | Group::Git
            | Group::Repositories
            | Group::Browser
            | Group::Labs
            | Group::OwnTools
            | Group::ScheduledTasks
            | Group::Archived
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, size, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn the_sentence_lists_pinned_first_and_a_removed_project_stays_unavailable(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&data.path().join("data")).unwrap();
        let [a, b, c] = ["a", "b", "c"].map(|name| {
            let dir = data.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            engine.add_project(&dir).unwrap().id
        });
        engine.set_project_pinned(&b, true).unwrap();
        engine.set_project_archived(&c, true).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(size(px(1200.), px(740.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(window.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("settings-scope").is_none(), "General");
            view.update(app, |view, cx| {
                view.select_tab(SettingsTab::Worktrees, window, cx)
            });
            window.render_frame(app);
            assert!(window.try_find("settings-scope").is_some());
            let listed: Vec<_> = (view.read(app).scope.listed.iter())
                .map(|pick| pick.value.clone())
                .collect();
            assert_eq!(listed, [None, Some(b.clone()), Some(a.clone())]);
            view.update(app, |view, cx| {
                view.set_scope(Some(a.clone()), window, cx);
            });
            // The list is not read again on every frame, only when asked for.
            window.render_frame(app);
            let dir = data.path().join("d");
            std::fs::create_dir(&dir).unwrap();
            engine.add_project(&dir).unwrap();
            window.render_frame(app);
            assert_eq!(view.read(app).scope.listed.len(), 3);
            engine.remove_project(&a).unwrap();
            view.update(app, |view, cx| {
                view.select_tab(SettingsTab::Worktrees, window, cx)
            });
            window.render_frame(app);
            view.update(app, |view, cx| {
                assert_eq!(view.scoped(), Some(&a));
                assert_eq!(view.scope_name(), None);
                // Nothing written now reaches the other projects.
                let before = view.engine.settings().unwrap();
                view.set(cx, |s| s.auto_pull = !s.auto_pull);
                assert_eq!(view.engine.settings().unwrap(), before);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn no_control_of_a_project_page_writes_for_all_projects(cx: &mut gpui_kit::TestAppContext) {
        // Every page with a project picked: a control is off, belongs to the
        // window, or is one of these, which write the project's own value. A new
        // control fails here until it is one of the three.
        const WINDOW: &[&str] = &["settings-scope", "settings-close"];
        const PROJECT: &[&str] = &[
            "from-",
            "reset-",
            "project-",
            "cleanup-",
            "toggle-add-mcp",
            "task-new",
            "isolation",
            "runtime",
            "from-remote",
            "submodules",
            "auto-pull",
            "merge-method",
            "agent-browser-access",
            "multi-combo-box",
        ];
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&data.path().join("data")).unwrap();
        let dir = data.path().join("a");
        std::fs::create_dir(&dir).unwrap();
        let a = engine.add_project(&dir).unwrap().id;
        // The fields that show only when chosen.
        let mut settings = engine.settings().unwrap();
        settings.text_generation.branch_naming = perihelion_engine::BranchNaming::Custom;
        settings.text_generation.style = perihelion_engine::WritingStyle::Custom;
        engine.save_settings(&settings).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(size(px(1200.), px(4000.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(window.into(), |_, window, app| {
            let tabs = SettingsTab::GROUPS.iter().flat_map(|g| g.1.iter().copied());
            for tab in tabs.filter(|t| t.per_project()) {
                view.update(app, |view, cx| {
                    view.select_tab(tab, window, cx);
                    view.set_scope(Some(a.clone()), window, cx);
                });
                window.render_frame(app);
                for el in gpui_kit::base::test_support::snapshots(window) {
                    let id = match el.path().last() {
                        Some(gpui_kit::ElementId::Name(name)) => name.to_string(),
                        Some(gpui_kit::ElementId::NamedInteger(name, _)) => name.to_string(),
                        _ => continue,
                    };
                    if el.role().is_none()
                        || el.disabled() == Some(true)
                        || el.label() == Some("Search settings")
                        || WINDOW.contains(&id.as_str())
                        || id.starts_with("tab-")
                        || PROJECT.iter().any(|own| id.starts_with(own))
                    {
                        continue;
                    }
                    panic!("{}: \"{id}\" writes for all projects", tab.label());
                }
            }
        })
        .unwrap();
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn what_a_policy_holds_shows_as_managed_on_a_projects_page(cx: &mut gpui_kit::TestAppContext) {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&data.path().join("data")).unwrap();
        let dir = data.path().join("a");
        std::fs::create_dir(&dir).unwrap();
        let a = engine.add_project(&dir).unwrap().id;
        let path = data.path().join("policy.json");
        std::fs::write(
            &path,
            r#"{"schemaVersion":1,"organization":"Example Corp",
                "limits":{"providers":{"allowedDrivers":["claudeAgent"]}},
                "settings":{"cleanup.worktree_on_merge":{"value":true,"locked":true}}}"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let owner = std::fs::metadata(&path).unwrap().uid();
        engine.load_managed_policy(&path, owner).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(size(px(1200.), px(4000.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(window.into(), |_, window, app| {
            let show = |tab, window: &mut Window, app: &mut App| {
                view.update(app, |view, cx| {
                    view.select_tab(tab, window, cx);
                    view.set_scope(Some(a.clone()), window, cx);
                });
                window.render_frame(app);
            };
            show(SettingsTab::Providers, window, app);
            assert_eq!(window.find("project-agent-codex").disabled(), Some(true));
            assert_ne!(
                window.find("project-agent-claude-code").disabled(),
                Some(true)
            );
            show(SettingsTab::Worktrees, window, app);
            assert_eq!(window.find("cleanup-merged").disabled(), Some(true));
            assert_ne!(window.find("cleanup-unchanged").disabled(), Some(true));
        })
        .unwrap();
    }
}
