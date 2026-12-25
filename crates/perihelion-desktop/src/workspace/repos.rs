//! Multi-repo projects: linking another repository to a project from its
//! menu, and unlinking it again.

use perihelion_engine::LinkedRepo;

use super::*;

impl Workspace {
    /// "Link another repository…": asks for a folder and links the git
    /// repository it is in. Chats made from now on get a worktree of it.
    pub(super) fn link_repo(
        &mut self,
        project_id: &ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Link".into()),
        });
        let engine = self.engine.clone();
        let project_id = project_id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let result = cx
                .background_spawn(async move { engine.link_repo(&project_id, &path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(repo) => {
                        this.notice = Some(
                            format!(
                                "Linked {}. New worktree chats get their own worktree of it.",
                                repo.name
                            )
                            .into(),
                        );
                        this.reload_projects();
                    }
                    Err(error) => this.fail("Couldn't link the repository", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Unlinks a repository. Worktrees chats already have of it stay.
    pub(super) fn unlink_repo(
        &mut self,
        project_id: &ProjectId,
        repo: &LinkedRepo,
        cx: &mut Context<Self>,
    ) {
        match self.engine.unlink_repo(project_id, &repo.root_path) {
            Ok(()) => {
                self.notice = Some(format!("Unlinked {}.", repo.name).into());
                self.reload_projects();
            }
            Err(error) => self.fail("Couldn't unlink the repository", error),
        }
        cx.notify();
    }

    /// `text` about a git step in the chat's own checkout, led by the
    /// project's name when the chat has other repositories too.
    pub(super) fn in_main_repository(&self, text: String) -> String {
        match self.review_repositories().first() {
            Some((name, path)) if self.open.as_ref().is_some_and(|open| open.workdir == *path) => {
                format!("{name}: {text}")
            }
            _ => text,
        }
    }

    /// The repositories the review panel can switch between for the open
    /// chat: its own checkout first, then the linked ones.
    pub(super) fn review_repositories(&self) -> Vec<(SharedString, PathBuf)> {
        let Some(open) = &self.open else {
            return Vec::new();
        };
        let repos = self.engine.thread_repos(&open.thread).unwrap_or_default();
        if repos.is_empty() {
            return Vec::new();
        }
        let main = self
            .projects
            .iter()
            .find(|entry| entry.project.id == open.thread.project_id)
            .map(|entry| entry.project.name.clone())
            .unwrap_or_else(|| "This project".to_owned());
        // A plain project folder is not a repository to review.
        let own = open
            .workdir
            .ancestors()
            .any(|dir| dir.join(".git").exists());
        own.then(|| (SharedString::from(main), open.workdir.clone()))
            .into_iter()
            .chain(
                repos
                    .into_iter()
                    .map(|repo| (SharedString::from(repo.name), repo.path)),
            )
            .collect()
    }
}
