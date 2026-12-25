//! Which of the project's linked repositories the open chat works in. A new
//! chat can drop and take them; a started one can only take more.

use super::*;

impl Workspace {
    /// The control by the composer, for a worktree chat of a project with
    /// linked repositories.
    pub(super) fn render_thread_repos(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        open.thread.worktree_path.as_ref()?;
        let repos = self.engine.linked_repos(&open.thread.project_id).ok()?;
        if repos.is_empty() {
            return None;
        }
        let left_out = self.engine.repos_left_out(&open.thread.id).ok()?;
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
                cx.notify();
            });
        })
        .detach();
    }
}
