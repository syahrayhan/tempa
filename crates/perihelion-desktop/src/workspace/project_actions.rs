//! A project menu's entries for pinning, archiving and its icon.

use gpui_kit::component::menu::PopupMenu;
use perihelion_engine::ProjectMeta;

use super::render::context_menu;
use super::*;

impl Workspace {
    /// The pin, icon and archive entries of a project's menu.
    pub(super) fn project_meta_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        project: &ProjectId,
        meta: &ProjectMeta,
    ) -> PopupMenu {
        let (pinned, archived) = (meta.pinned, meta.archived);
        let (pin_owner, pin_id) = (owner.clone(), project.clone());
        let (archive_owner, archive_id) = (owner.clone(), project.clone());
        let (icon_owner, icon_id) = (owner.clone(), project.clone());
        menu.item(
            context_menu::command(if pinned {
                "Unpin project"
            } else {
                "Pin project"
            })
            .on_click(move |_, _, cx| {
                let _ =
                    pin_owner.update(cx, |this, cx| this.set_project_pinned(&pin_id, !pinned, cx));
            }),
        )
        .item(
            context_menu::command("Choose icon…").on_click(move |_, window, cx| {
                let _ =
                    icon_owner.update(cx, |this, cx| this.open_project_icon(&icon_id, window, cx));
            }),
        )
        .item(
            context_menu::command(if archived {
                "Unarchive project"
            } else {
                "Archive project"
            })
            .on_click(move |_, _, cx| {
                let _ = archive_owner.update(cx, |this, cx| {
                    this.set_project_archived(&archive_id, !archived, cx)
                });
            }),
        )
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
                // A filter on a project that left the pickers would hide the rest.
                if archived && self.project_scope.as_ref() == Some(project) {
                    self.project_scope = None;
                }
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
            owner.project_scope = Some(first.clone());
            owner.set_project_archived(&first, true, cx);
            (first, second)
        });
        cx.update_window(window, |_, window, app| window.render_frame(app))
            .unwrap();
        owner.read_with(cx, |owner, _| {
            assert_eq!(owner.project_scope, None);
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
}
