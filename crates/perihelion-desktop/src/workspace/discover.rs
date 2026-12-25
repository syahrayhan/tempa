//! Keeps the list of repositories inside each project folder current: opening
//! a chat looks again, off the UI thread.

use super::*;

impl Workspace {
    pub(super) fn refresh_repos(&mut self, project_id: &ProjectId, cx: &mut Context<Self>) {
        if !self.scanning.insert(project_id.clone()) {
            return;
        }
        let engine = self.engine.clone();
        let id = project_id.clone();
        let task = cx.background_spawn({
            let id = id.clone();
            async move { engine.scan_repositories(&id) }
        });
        cx.spawn(async move |this, cx| {
            let found = task.await;
            let _ = this.update(cx, |this, cx| {
                this.scanning.remove(&id);
                // Saved here, so it can't race a link or unlink from a menu.
                match found.and_then(|found| this.engine.apply_discovered(&id, &found)) {
                    Ok(true) => {
                        this.reload_projects();
                        cx.notify();
                    }
                    Ok(false) => {}
                    Err(error) => log::warn!("couldn't look for repositories: {error}"),
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn a_repository_cloned_into_the_folder_is_listed_on_the_next_look(cx: &mut TestAppContext) {
        let (owner, _window, _, _dirs) = window_with_chats(cx, &["One"]);
        let (project, root) = owner.read_with(cx, |owner, _| {
            let project = &owner.projects[0].project;
            (project.id.clone(), project.root_path.clone())
        });
        let nested = std::path::Path::new(&root).join("api");
        std::fs::create_dir(&nested).unwrap();
        perihelion_git::init_repository(&nested).unwrap();
        owner.update(cx, |owner, cx| owner.refresh_repos(&project, cx));
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| {
            let names: Vec<_> = owner.projects[0].repos.iter().map(|r| &r.name).collect();
            assert_eq!(names, ["api"]);
        });
    }
}
