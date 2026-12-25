//! "Add folders from .code-workspace…": shows what the file lists, and links it
//! once the user has seen every path.

use perihelion_engine::WorkspaceImport;

use super::*;

impl Workspace {
    pub(super) fn import_code_workspace(
        &mut self,
        project_id: &ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        let project_id = project_id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let id = project_id.clone();
            let found = cx
                .background_spawn(async move { engine.code_workspace_folders(&id) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match found {
                    Ok(import) if import.folders.is_empty() => {
                        this.notice = Some(nothing_to_add(&import).into());
                    }
                    Ok(import) => this.ask_add_folders(project_id, import, window, cx),
                    Err(error) => this.fail("Couldn't read the workspace file", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ask_add_folders(
        &mut self,
        project_id: ProjectId,
        import: WorkspaceImport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        let file = import.file.clone().unwrap_or_default();
        let lines = listing(&import);
        let paths: Vec<PathBuf> = import.folders.into_iter().map(|f| f.path).collect();
        crate::motion::alert(window, cx, move |alert, _, _| {
            let (owner, project_id, paths) = (owner.clone(), project_id.clone(), paths.clone());
            alert
                .title(format!("Add folders from {file}?"))
                .description(
                    v_flex()
                        .gap_1()
                        .child("Chats of this project can read and change these repositories:")
                        .children(lines.clone()),
                )
                .confirm()
                .ok_text("Add folders")
                .on_ok(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.link_repos(project_id.clone(), paths.clone(), window, cx)
                    });
                    true
                })
        });
    }

    fn link_repos(
        &mut self,
        project_id: ProjectId,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    paths
                        .iter()
                        .map(|path| engine.link_shown_repo(&project_id, path))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let mut linked = Vec::new();
                let mut failed = None;
                for result in results {
                    match result {
                        Ok(repo) => linked.push(repo.name),
                        Err(error) => failed = Some(error),
                    }
                }
                this.notice = linked_notice(&linked, failed).map(Into::into);
                this.reload_projects();
                cx.notify();
            });
        })
        .detach();
    }
}

/// What was linked, and why not every folder was.
fn linked_notice(linked: &[String], failed: Option<perihelion_engine::Error>) -> Option<String> {
    let told = (!linked.is_empty()).then(|| format!("Linked {}.", linked.join(", ")));
    let Some(error) = failed else {
        return told;
    };
    let failed = format!("Couldn't link every folder: {error}");
    Some(match told {
        Some(told) => format!("{told} {failed}"),
        None => failed,
    })
}

fn nothing_to_add(import: &WorkspaceImport) -> String {
    match &import.file {
        None => "The project folder has no .code-workspace file that can be read.".to_owned(),
        Some(file) => format!("{file} lists no repository that is not linked already."),
    }
}

/// Every folder that would be added, then what is left out.
fn listing(import: &WorkspaceImport) -> Vec<String> {
    let mut lines: Vec<String> = import
        .folders
        .iter()
        .map(|folder| {
            let outside = if folder.outside_home {
                " (outside your home folder)"
            } else {
                ""
            };
            format!("{}{outside}", folder.path.display())
        })
        .collect();
    if !import.skipped.is_empty() {
        lines.push(format!(
            "Left out, not a repository: {}",
            import
                .skipped
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use perihelion_engine::WorkspaceFolder;

    use super::*;

    #[test]
    fn a_link_that_failed_is_not_said_to_be_linked() {
        let failed = || Some(perihelion_engine::Error::Invalid("gone".into()));
        assert_eq!(
            linked_notice(&[], failed()).unwrap(),
            "Couldn't link every folder: gone"
        );
        assert_eq!(
            linked_notice(&["api".into()], failed()).unwrap(),
            "Linked api. Couldn't link every folder: gone"
        );
        assert_eq!(linked_notice(&["api".into()], None).unwrap(), "Linked api.");
    }

    #[test]
    fn a_folder_outside_home_is_said_to_be() {
        let folder = |path: &str, outside_home| WorkspaceFolder {
            path: path.into(),
            outside_home,
        };
        let import = WorkspaceImport {
            file: Some("app.code-workspace".into()),
            folders: vec![folder("/home/a/api", false), folder("/srv/web", true)],
            skipped: vec!["/srv/notes".into()],
        };
        assert_eq!(
            listing(&import),
            [
                "/home/a/api",
                "/srv/web (outside your home folder)",
                "Left out, not a repository: /srv/notes",
            ]
        );
    }
}
