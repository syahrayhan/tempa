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

    /// What leads a notice about a git step in the chat's own checkout: the
    /// project's name when the chat has other repositories too, else nothing.
    /// Read before the step starts: another chat may be open when it ends.
    pub(super) fn main_repository_prefix(&self) -> String {
        match self.review_repositories().first() {
            Some((name, path)) if self.open.as_ref().is_some_and(|open| open.workdir == *path) => {
                format!("{name}: ")
            }
            _ => String::new(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, px, size};
    use std::process::Command;

    fn git(dir: &std::path::Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    #[gpui_kit::test]
    fn a_git_result_names_the_repository_it_started_in(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let [app_dir, api_dir, other_dir, remote] = ["app", "api", "other", "remote"].map(|name| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let bare = if name == "remote" {
                "--bare"
            } else {
                "--quiet"
            };
            git(&dir, &["init", bare, "-b", "main"]);
            if name != "remote" {
                git(&dir, &["commit", "-q", "--allow-empty", "-m", "first"]);
            }
            dir.canonicalize().unwrap()
        });
        // Publishing from `main` is refused.
        git(&app_dir, &["checkout", "-q", "-b", "work"]);
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(&app_dir).unwrap();
        engine.link_repo(&project.id, &api_dir).unwrap();
        let other = engine.add_project(&other_dir).unwrap();
        let chat = |project: &ProjectId| {
            engine
                .create_thread(project, "t", Isolation::ProjectRoot)
                .unwrap()
                .id
        };
        let (here, elsewhere) = (chat(&project.id), chat(&other.id));
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = owner.unwrap();
        cx.run_until_parked();
        // Starts a step in `here` and leaves for the other chat before it ends.
        let mut told = |step: &dyn Fn(&mut Workspace, &mut Context<Workspace>)| {
            cx.update_window(frame.into(), |_, window, app| {
                view.update(app, |ws, cx| {
                    ws.open_thread(&here, window, cx);
                    step(ws, cx);
                    ws.open_thread(&elsewhere, window, cx);
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.read(|app| view.read(app).notice.as_ref().unwrap().to_string())
        };
        // No remote yet.
        let failed = told(&|ws, cx| ws.push_branch(cx));
        assert!(failed.starts_with("app: Couldn't push"), "{failed}");
        let failed = told(&|ws, cx| ws.publish("work".into(), false, false, cx));
        assert!(failed.starts_with("app: Couldn't finish"), "{failed}");
        git(
            &app_dir,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        let pushed = told(&|ws, cx| ws.publish("work".into(), false, false, cx));
        assert_eq!(pushed, "app: Pushed.");
        let pushed = told(&|ws, cx| ws.push_branch(cx));
        assert!(pushed.starts_with("app: Pushed."), "{pushed}");
    }
}
