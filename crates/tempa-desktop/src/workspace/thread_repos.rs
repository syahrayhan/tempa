//! Which of the project's linked repositories the open chat works in. A new
//! chat can drop and take them; a started one can only take more.

use std::collections::BTreeSet;

use tempa_engine::LinkedRepo;

use super::*;

/// The project's linked repositories and the ones the chat leaves out, kept
/// with the open chat so that drawing it asks the store nothing.
#[derive(Default)]
pub(super) struct Linked {
    repos: Vec<LinkedRepo>,
    left_out: BTreeSet<String>,
}

impl Workspace {
    /// Reads the open chat's repositories again: it was opened, or they changed.
    pub(super) fn reload_thread_repos(&mut self) {
        let Some(open) = &mut self.open else { return };
        let repos = self.engine.linked_repos(&open.thread.project_id);
        let left_out = self.engine.repos_left_out(&open.thread.id);
        open.linked_repos = match (repos, left_out) {
            (Ok(repos), Ok(left_out)) => Linked { repos, left_out },
            // Unknown: no control rather than a wrong one.
            _ => Linked::default(),
        };
    }

    /// The control by the composer, for a worktree chat of a project with
    /// linked repositories.
    pub(super) fn render_thread_repos(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        open.thread.worktree_path.as_ref()?;
        let Linked { repos, left_out } = &open.linked_repos;
        if repos.is_empty() {
            return None;
        }
        let (repos, left_out) = (repos.clone(), left_out.clone());
        let started = !open.items.is_empty();
        let label = format!(
            "Repositories {} of {}",
            repos.len()
                - repos
                    .iter()
                    .filter(|r| left_out.contains(&r.root_path))
                    .count(),
            repos.len()
        );
        let owner = cx.entity().downgrade();
        let id = open.thread.id.clone();
        Some(
            h_flex()
                .child(
                    Button::new("thread-repositories")
                        .ghost()
                        .xsmall()
                        .label(label)
                        .accessibility_label("Choose the chat's repositories")
                        .icon(IconName::ChevronDown)
                        .dropdown_menu(move |menu, _, _| {
                            repos.iter().fold(menu, |menu, repo| {
                                let included = !left_out.contains(&repo.root_path);
                                let (owner, id) = (owner.clone(), id.clone());
                                let root = repo.root_path.clone();
                                menu.item(
                                    PopupMenuItem::new(repo.name.clone())
                                        .checked(included)
                                        .disabled(included && started)
                                        .on_click(move |_, _, cx| {
                                            let _ = owner.update(cx, |this, cx| {
                                                this.set_thread_repo(&id, &root, !included, cx)
                                            });
                                        }),
                                )
                            })
                        }),
                )
                .into_any_element(),
        )
    }

    fn set_thread_repo(
        &mut self,
        id: &ThreadId,
        root: &str,
        included: bool,
        cx: &mut Context<Self>,
    ) {
        let Ok(workdir) = self.engine.workdir_of(id) else {
            return;
        };
        let inserted = self.git_busy.update(cx, |busy, cx| {
            let inserted = busy.insert(workdir.clone());
            cx.notify();
            inserted
        });
        if !inserted {
            self.notice = Some(crate::review_view::ANOTHER_GIT_STEP.into());
            cx.notify();
            return;
        }
        let engine = self.engine.clone();
        let in_use = self.folders_in_use(cx);
        let (id, root) = (id.clone(), root.to_owned());
        let busy = self.git_busy.clone();
        cx.spawn(async move |this, cx| {
            let done = cx
                .background_spawn(
                    async move { engine.set_thread_repo(&id, &root, included, &in_use) },
                )
                .await;
            release_git(&busy, &workdir, cx);
            let _ = this.update(cx, |this, cx| {
                match done {
                    Ok(Some(warning)) => this.notice = Some(warning.into()),
                    Ok(None) => {}
                    Err(error) => this.fail("Couldn't change the chat's repositories", error),
                }
                this.reload_thread_repos();
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::Root;

    #[gpui_kit::test]
    fn the_open_chat_keeps_its_repositories_and_reads_them_again_on_a_change(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            assert!(
                std::process::Command::new("git")
                    .args(["init", "-q"])
                    .current_dir(&dir)
                    .status()
                    .unwrap()
                    .success()
            );
            dir
        };
        let engine = Engine::open(&tmp.path().join("data")).unwrap();
        let project = engine.add_project(&folder("app")).unwrap();
        engine.link_repo(&project.id, &folder("api")).unwrap();
        engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap();
        cx.update(gpui_kit::init);
        let mut workspace = None;
        cx.add_window(|window, app| {
            let view = app.new(|cx| Workspace::new(engine, tmp.path().join("data"), window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, app)
        });
        cx.run_until_parked();
        workspace.unwrap().update(cx, |ws, cx| {
            let shown = |ws: &Workspace| ws.open.as_ref().unwrap().linked_repos.repos.clone();
            let repos = shown(ws);
            assert_eq!(repos.len(), 1);
            ws.unlink_repo(&project.id, &repos[0], cx);
            assert!(shown(ws).is_empty());
        });
    }
}
