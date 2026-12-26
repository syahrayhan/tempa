//! The menu of a project, and pinning and archiving from it.

use gpui_kit::component::menu::PopupMenu;
use perihelion_engine::ProjectMeta;

use super::*;
use crate::menus::{self, Entry};

impl Workspace {
    /// The rows of a project's menu: T3 Code's four, then what only Perihelion has.
    fn project_entries(
        owner: &WeakEntity<Self>,
        project: &Project,
        repos: &[perihelion_engine::LinkedRepo],
        meta: &ProjectMeta,
    ) -> Vec<Entry> {
        let run =
            |label: SharedString, act: fn(&mut Self, &Project, &mut Window, &mut Context<Self>)| {
                let (owner, project) = (owner.clone(), project.clone());
                Entry::new(label).run(move |window, cx| {
                    let _ = owner.update(cx, |this, cx| act(this, &project, window, cx));
                })
            };
        let (pinned, archived) = (meta.pinned, meta.archived);
        let new_chat = run("New chat".into(), |this, project, window, cx| {
            this.new_thread(&project.id, window, cx)
        });
        let copy_path = {
            let path = project.root_path.clone();
            Entry::new("Copy path").run(move |_, cx| {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(path.clone()));
            })
        };
        let pin = if pinned {
            run("Unpin project".into(), |this, project, _, cx| {
                this.set_project_pinned(&project.id, false, cx)
            })
            .icon(IconName::PinOff)
        } else {
            run("Pin project".into(), |this, project, _, cx| {
                this.set_project_pinned(&project.id, true, cx)
            })
            .icon(IconName::Pin)
        };
        let settings = run("Project settings".into(), |this, project, window, cx| {
            this.open_project_defaults(project, window, cx)
        })
        .icon(IconName::Settings);

        let mut chats = vec![
            run("New chat (Worktree)".into(), |this, project, window, cx| {
                this.new_chat_isolated(&project.id, Isolation::Worktree, window, cx)
            }),
            run(
                "New chat (Worktree, with my changes)".into(),
                |this, project, window, cx| this.new_chat_with_changes(&project.id, window, cx),
            ),
            run(
                "New chat (Project root)".into(),
                |this, project, window, cx| {
                    this.new_chat_isolated(&project.id, Isolation::ProjectRoot, window, cx)
                },
            ),
            run(
                "Import agent sessions".into(),
                |this, project, window, cx| this.start_import(&project.id, "", window, cx),
            ),
        ];
        let mut folders = vec![
            run(
                "Publish repository…".into(),
                |this, project, window, cx| this.open_publish(&project.root_path, window, cx),
            ),
            run(
                "Link another repository…".into(),
                |this, project, window, cx| this.link_repo(&project.id, window, cx),
            ),
            run(
                "Add folders from .code-workspace…".into(),
                |this, project, window, cx| this.import_code_workspace(&project.id, window, cx),
            ),
        ];
        folders.extend(repos.iter().map(|repo| {
            let (owner, id, repo) = (owner.clone(), project.id.clone(), repo.clone());
            Entry::new(format!("Unlink {}", repo.name)).run(move |_, cx| {
                let _ = owner.update(cx, |this, cx| this.unlink_repo(&id, &repo, cx));
            })
        }));
        let icon = run("Choose icon…".into(), |this, project, window, cx| {
            this.open_project_icon(&project.id, window, cx)
        });
        let archive = {
            let (owner, id) = (owner.clone(), project.id.clone());
            let label = if archived {
                "Unarchive project"
            } else {
                "Archive project"
            };
            Entry::new(label).run(move |_, cx| {
                let _ = owner.update(cx, |this, cx| this.set_project_archived(&id, !archived, cx));
            })
        };
        let reveal = {
            let path = project.root_path.clone();
            Entry::new(REVEAL_LABEL).run(move |_, _| reveal_in_file_manager(&path))
        };
        let remove = {
            let (owner, project) = (owner.clone(), project.clone());
            Entry::new("Remove project from Perihelion…")
                .danger()
                .run(move |window, cx| {
                    Self::ask_remove_project(&owner, project.clone(), window, cx)
                })
        };
        chats.append(
            &mut menus::groups(vec![
                folders,
                vec![icon, archive],
                vec![reveal],
                vec![remove],
            ])
            .into_iter()
            .enumerate()
            .map(|(ix, row)| if ix == 0 { row.separated() } else { row })
            .collect(),
        );
        vec![
            new_chat,
            copy_path,
            pin,
            settings,
            Entry::new("More").children(chats),
        ]
    }

    /// The menu of a project, wherever its name stands.
    pub(super) fn project_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        project: &Project,
        repos: &[perihelion_engine::LinkedRepo],
        meta: &ProjectMeta,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let entries = Self::project_entries(owner, project, repos, meta);
        menus::fill(menu, &entries, window, cx)
    }

    pub(super) fn set_project_pinned(
        &mut self,
        project: &ProjectId,
        pinned: bool,
        cx: &mut Context<Self>,
    ) {
        match self.engine.set_project_pinned(project, pinned) {
            Ok(()) => self.reload_projects(),
            Err(error) => self.fail("Couldn't pin the project", error),
        }
        cx.notify();
    }

    fn set_project_archived(
        &mut self,
        project: &ProjectId,
        archived: bool,
        cx: &mut Context<Self>,
    ) {
        match self.engine.set_project_archived(project, archived) {
            Ok(()) => {
                self.reload_projects();
            }
            Err(error) => self.fail("Couldn't archive the project", error),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn pinned_projects_lead_and_archived_ones_keep_their_chats(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One"]);
        let folder = tempfile::tempdir().unwrap();
        let (first, second) = owner.update(cx, |owner, cx| {
            let second = owner.engine.add_project(folder.path()).unwrap().id;
            let first = owner.projects[0].project.id.clone();
            owner.set_project_pinned(&second, true, cx);
            assert_eq!(owner.projects[0].project.id, second);
            owner.set_project_scope(vec![first.clone()], cx);
            assert_eq!(owner.scoped_projects().len(), 1);
            owner.set_project_archived(&first, true, cx);
            (first, second)
        });
        cx.update_window(window, |_, window, app| window.render_frame(app))
            .unwrap();
        owner.read_with(cx, |owner, _| {
            // A filter on a project that left the menu would hide the rest.
            assert!(owner.scoped_projects().is_empty());
            assert!(owner.visible_threads().contains(&chats[0]));
            let archived: Vec<_> = owner
                .projects
                .iter()
                .filter(|entry| entry.meta.archived)
                .map(|entry| entry.project.id.clone())
                .collect();
            assert_eq!(archived, std::slice::from_ref(&first));
            assert_ne!(first, second);
        });
    }

    use crate::menus::outline;

    #[gpui_kit::test]
    fn a_projects_menu_leads_with_t3_codes_rows(cx: &mut TestAppContext) {
        let (owner, _, _, _dirs) = window_with_chats(cx, &["One"]);
        cx.update(|app| {
            let entry = &owner.read(app).projects[0];
            let rows = outline(&super::Workspace::project_entries(
                &owner.downgrade(),
                &entry.project,
                &entry.repos,
                &entry.meta,
            ));
            assert_eq!(
                rows,
                [
                    "New chat",
                    "Copy path",
                    "Pin project",
                    "Project settings",
                    "More",
                    "More > New chat (Worktree)",
                    "More > New chat (Worktree, with my changes)",
                    "More > New chat (Project root)",
                    "More > Import agent sessions",
                    "More > ---",
                    "More > Publish repository…",
                    "More > Link another repository…",
                    "More > Add folders from .code-workspace…",
                    "More > ---",
                    "More > Choose icon…",
                    "More > Archive project",
                    "More > ---",
                    &format!("More > {}", super::REVEAL_LABEL),
                    "More > ---",
                    "More > Remove project from Perihelion…",
                ]
            );
        });
    }
}
