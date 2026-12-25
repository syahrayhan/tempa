//! The folders a project's `.code-workspace` file lists, offered to be linked
//! as repositories. The file comes from the repository, so nothing it names is
//! linked before the user has seen it.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use perihelion_core::ProjectId;
use serde::Deserialize;

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::repos::MAX_LINKED;

/// A workspace file is a short list of folders; anything bigger is not read.
const MAX_BYTES: u64 = 1024 * 1024;

/// What a `.code-workspace` file would add to a project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceImport {
    /// The file that was read, `None` when the project folder has none that reads.
    pub file: Option<String>,
    pub folders: Vec<WorkspaceFolder>,
    /// Listed folders that are there but are not a repository of their own.
    pub skipped: Vec<PathBuf>,
}

/// One repository a workspace file lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceFolder {
    /// Where it really is, with links resolved.
    pub path: PathBuf,
    pub outside_home: bool,
}

#[derive(Deserialize)]
struct CodeWorkspace {
    folders: Vec<ListedFolder>,
}

#[derive(Deserialize)]
struct ListedFolder {
    #[serde(default)]
    path: Option<String>,
}

/// `text` without the comments and trailing commas a workspace file may hold.
fn plain_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let (mut quoted, mut escaped) = (false, false);
    // Where a comma that may turn out to be trailing stands in `out`.
    let mut comma = None;
    while let Some(c) = chars.next() {
        if quoted {
            out.push(c);
            quoted = escaped || c != '"';
            escaped = !escaped && c == '\\';
            continue;
        }
        match (c, chars.peek()) {
            ('/', Some('/')) => while chars.next_if(|c| *c != '\n').is_some() {},
            ('/', Some('*')) => {
                chars.next();
                let mut star = false;
                for c in chars.by_ref() {
                    if star && c == '/' {
                        break;
                    }
                    star = c == '*';
                }
                out.push(' ');
            }
            _ => {
                if matches!(c, ']' | '}')
                    && let Some(at) = comma
                {
                    out.replace_range(at..=at, " ");
                }
                if !c.is_whitespace() {
                    comma = (c == ',').then_some(out.len());
                }
                quoted = c == '"';
                out.push(c);
            }
        }
    }
    out
}

/// The folders listed by the file at `path`, `None` when it is not a regular
/// file that reads as a workspace.
fn listed(path: &Path) -> Option<Vec<String>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    let workspace: CodeWorkspace = serde_json::from_str(&plain_json(&text)).ok()?;
    Some(
        workspace
            .folders
            .into_iter()
            .filter_map(|folder| folder.path.filter(|path| !path.is_empty()))
            .collect(),
    )
}

impl Engine {
    /// The repositories the project's first readable `.code-workspace` file
    /// lists and the project does not cover yet. Reads the disk and runs git,
    /// so call it off the UI thread; nothing is linked.
    pub fn code_workspace_folders(&self, project_id: &ProjectId) -> Result<WorkspaceImport> {
        let project = self.project_of(project_id)?;
        let root = Path::new(&project.root_path);
        let real_root = root
            .canonicalize()
            .map_err(|e| Error::io(format!("opening {}", root.display()), e))?;
        let mut files: Vec<String> = std::fs::read_dir(root)
            .map_err(|e| Error::io(format!("reading {}", root.display()), e))?
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.ends_with(".code-workspace"))
            .collect();
        files.sort();
        // A broken file must not hide a good one after it.
        let Some((file, paths)) = files
            .into_iter()
            .find_map(|name| listed(&root.join(&name)).map(|paths| (name, paths)))
        else {
            return Ok(WorkspaceImport::default());
        };
        let home = std::env::home_dir().map(|home| home.canonicalize().unwrap_or(home));
        let linked = self.linked_repos(project_id)?;
        let room = MAX_LINKED.saturating_sub(linked.len());
        let mut import = WorkspaceImport {
            file: Some(file),
            ..WorkspaceImport::default()
        };
        for path in paths {
            // A folder that is not there has nothing to link.
            let Ok(path) = root.join(path).canonicalize() else {
                continue;
            };
            // The project's own folder and its parents are never linked.
            if real_root.starts_with(&path)
                || linked.iter().any(|repo| Path::new(&repo.root_path) == path)
                || import.folders.iter().any(|folder| folder.path == path)
                || import.skipped.contains(&path)
            {
                continue;
            }
            // Only a repository's own top folder: a folder deeper inside one
            // would link more than the file names.
            let own_root = perihelion_git::Repo::discover(&path)
                .is_ok_and(|repo| repo.root().canonicalize().is_ok_and(|top| top == path));
            if !own_root {
                import.skipped.push(path);
            } else if import.folders.len() < room {
                import.folders.push(WorkspaceFolder {
                    outside_home: !home.as_ref().is_some_and(|home| path.starts_with(home)),
                    path,
                });
            }
        }
        Ok(import)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_and_trailing_commas_go_but_strings_stay() {
        let text = r#"{ // note
            "folders": [ {"path": "a//b,]"}, /* {"path": "gone"} */ {"path": "c"}, ], // end
        }"#;
        let parsed: serde_json::Value = serde_json::from_str(&plain_json(text)).unwrap();
        assert_eq!(parsed["folders"][0]["path"], "a//b,]");
        assert_eq!(parsed["folders"][1]["path"], "c");
        assert_eq!(parsed["folders"].as_array().unwrap().len(), 2);
        assert_eq!(plain_json(r#""\\" // x"#), r#""\\" "#);
    }

    #[test]
    fn lists_repositories_the_project_does_not_cover() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let repo = |name: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            perihelion_git::init_repository(&dir).unwrap();
            dir.canonicalize().unwrap()
        };
        let app = repo("app");
        let api = repo("api");
        std::fs::create_dir_all(api.join("src")).unwrap();
        std::fs::create_dir_all(tmp.path().join("notes")).unwrap();
        let project = engine.add_project(&app).unwrap();
        assert_eq!(
            engine.code_workspace_folders(&project.id).unwrap(),
            WorkspaceImport::default()
        );
        std::fs::write(app.join("a.code-workspace"), "not json").unwrap();
        std::fs::write(
            app.join("b.code-workspace"),
            r#"{"folders": [{"path": "."}, {"path": ".."}, {"path": "../api"},
                {"path": "../api/src"}, {"path": "../notes"}, {"path": "../missing"},],}"#,
        )
        .unwrap();
        let import = engine.code_workspace_folders(&project.id).unwrap();
        assert_eq!(import.file.as_deref(), Some("b.code-workspace"));
        let paths: Vec<_> = import.folders.iter().map(|f| f.path.clone()).collect();
        assert_eq!(paths, std::slice::from_ref(&api));
        // A temporary folder is not inside the home folder.
        assert!(import.folders[0].outside_home);
        assert_eq!(import.skipped.len(), 2, "{:?}", import.skipped);
        engine.link_repo(&project.id, &api).unwrap();
        let import = engine.code_workspace_folders(&project.id).unwrap();
        assert!(import.folders.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_swapped_after_it_was_shown_is_not_linked() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let repo = |name: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            perihelion_git::init_repository(&dir).unwrap();
            dir.canonicalize().unwrap()
        };
        let (app, api, secret) = (repo("app"), repo("api"), repo("secret"));
        let project = engine.add_project(&app).unwrap();
        std::fs::rename(&api, tmp.path().join("moved")).unwrap();
        std::os::unix::fs::symlink(&secret, &api).unwrap();
        let error = engine.link_shown_repo(&project.id, &api).unwrap_err();
        assert!(error.to_string().contains("was not shown"), "{error}");
        assert!(engine.linked_repos(&project.id).unwrap().is_empty());
        assert_eq!(
            engine.link_shown_repo(&project.id, &secret).unwrap().name,
            "secret"
        );
    }
}
