//! Finds the git repositories inside a project folder and links them, so a
//! chat can work in all of them.
//!
//! A repository counts one level below the project folder, or two levels below
//! when the folder in between is not one itself. Hidden folders,
//! `node_modules`, linked worktrees, submodules, folders git ignores and the
//! `ignoreRepositories` of `perihelion.json` don't count.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use perihelion_core::ProjectId;

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::repos::{LinkedRepo, MAX_LINKED};
use crate::worktree_setup::ProjectConfig;

/// Folders looked at in one scan at most.
const MAX_FOLDERS: usize = 2_000;

/// The visible folders directly inside `dir`. Links are left alone.
fn folders(dir: &Path, budget: &mut usize) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with('.')
            && name != "node_modules"
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            found.push(entry.path());
        }
    }
    found.sort();
    found
}

/// Whether `dir` has a history of its own, which a linked worktree or a
/// submodule does not.
fn owns_history(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    let Ok(kind) = std::fs::symlink_metadata(&dot_git) else {
        return false;
    };
    if kind.is_dir() {
        return true;
    }
    // A `gitdir:` file is short; anything else is not read.
    if !kind.is_file() || kind.len() > 4_096 {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(&dot_git) else {
        return false;
    };
    let Some(target) = text.trim().strip_prefix("gitdir:") else {
        return false;
    };
    let git_dir = dir.join(target.trim());
    git_dir.join("HEAD").is_file()
        && !git_dir.join("commondir").exists()
        && !git_dir.to_string_lossy().contains("/.git/modules/")
}

/// The repositories inside `root`, unfiltered by git's ignore rules.
fn repositories(root: &Path) -> Vec<PathBuf> {
    let mut budget = MAX_FOLDERS;
    let mut found = Vec::new();
    for child in folders(root, &mut budget) {
        if child.join(".git").exists() {
            if owns_history(&child) {
                found.push(child);
            }
            continue;
        }
        let nested = folders(&child, &mut budget);
        found.extend(nested.into_iter().filter(|dir| owns_history(dir)));
    }
    found
}

fn hidden_key(project_id: &ProjectId) -> String {
    format!("project_repos_hidden.{}", project_id.as_str())
}

impl Engine {
    /// The repositories found inside the project's folder. Reads the disk and
    /// runs git, so call it off the UI thread; nothing is saved.
    pub fn scan_repositories(&self, project_id: &ProjectId) -> Result<Vec<PathBuf>> {
        let project = self.project_of(project_id)?;
        if self.is_scratch_project(&project) {
            return Ok(Vec::new());
        }
        let root = Path::new(&project.root_path);
        // A broken `perihelion.json` is reported where its scripts are used.
        let ignored = ProjectConfig::load(root)
            .map(|config| config.ignore_repositories)
            .unwrap_or_default();
        let in_repo = perihelion_git::Repo::discover(root).is_ok();
        Ok(repositories(root)
            .into_iter()
            .filter(|dir| {
                let Ok(relative) = dir.strip_prefix(root) else {
                    return false;
                };
                !ignored.iter().any(|entry| relative.starts_with(entry))
                    && !(in_repo && perihelion_git::is_ignored(root, relative))
            })
            .collect())
    }

    /// The repositories the user unlinked, which are not linked again.
    pub(crate) fn hidden_repos(&self, project_id: &ProjectId) -> Result<BTreeSet<String>> {
        let Some(json) = self.inner.store.get_setting(&hidden_key(project_id))? else {
            return Ok(BTreeSet::new());
        };
        serde_json::from_str(&json)
            .map_err(|e| Error::Invalid(format!("unlinked repositories of {project_id}: {e}")))
    }

    pub(crate) fn set_repo_hidden(
        &self,
        project_id: &ProjectId,
        root_path: &str,
        hidden: bool,
    ) -> Result<()> {
        let mut all = self.hidden_repos(project_id)?;
        let changed = if hidden {
            all.insert(root_path.to_owned())
        } else {
            all.remove(root_path)
        };
        if changed {
            let json = serde_json::to_string(&all)
                .map_err(|e| Error::Invalid(format!("unlinked repositories: {e}")))?;
            self.inner
                .store
                .set_setting(&hidden_key(project_id), &json)?;
        }
        Ok(())
    }

    /// Brings the linked repositories in line with a scan: found ones are
    /// linked, found ones that are gone are dropped, and those the user linked
    /// or unlinked stay as the user left them. Returns whether anything
    /// changed.
    pub fn apply_discovered(&self, project_id: &ProjectId, found: &[PathBuf]) -> Result<bool> {
        let project = self.project_of(project_id)?;
        let found: Vec<String> = found
            .iter()
            .map(|dir| dir.to_string_lossy().into_owned())
            .collect();
        let hidden = self.hidden_repos(project_id)?;
        let before = self.linked_repos(project_id)?;
        let mut repos: Vec<LinkedRepo> = before
            .iter()
            .filter(|repo| !repo.discovered || found.contains(&repo.root_path))
            .cloned()
            .collect();
        for root_path in found {
            if repos.len() >= MAX_LINKED {
                break;
            }
            if hidden.contains(&root_path) || repos.iter().any(|repo| repo.root_path == root_path) {
                continue;
            }
            let name = Path::new(&root_path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "repo".to_owned());
            repos.push(LinkedRepo {
                name: crate::repos::unique_name(&name, &project.name, &repos),
                root_path,
                discovered: true,
            });
        }
        if repos == before {
            return Ok(false);
        }
        self.save_linked_repos(project_id, &repos)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        perihelion_git::init_repository(dir).unwrap();
    }

    fn names(engine: &Engine, id: &ProjectId) -> Vec<String> {
        let repos = engine.linked_repos(id).unwrap();
        repos.into_iter().map(|repo| repo.name).collect()
    }

    fn refresh(engine: &Engine, id: &ProjectId) -> bool {
        let found = engine.scan_repositories(id).unwrap();
        engine.apply_discovered(id, &found).unwrap()
    }

    #[test]
    fn repositories_one_and_two_levels_down_are_linked_and_kept_fresh() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(&tmp.path().join("data")).unwrap();
        let shop = tmp.path().join("shop");
        repo(&shop.join("api"));
        repo(&shop.join("packages/web"));
        repo(&shop.join("packages/deep/too-far"));
        repo(&shop.join(".hidden"));
        repo(&shop.join("node_modules/dep"));
        repo(&shop.join("vendor/big"));
        git(
            &shop.join("api"),
            &["commit", "--allow-empty", "-qm", "one"],
        );
        git(
            &shop.join("api"),
            &["worktree", "add", "-q", "../api-wt", "-b", "side"],
        );
        std::fs::write(
            shop.join("perihelion.json"),
            r#"{"ignoreRepositories": ["vendor"]}"#,
        )
        .unwrap();
        let id = engine.add_project(&shop).unwrap().id;

        assert_eq!(names(&engine, &id), ["api", "web"], "linked when added");
        assert!(!refresh(&engine, &id), "nothing changed");

        // Unlinked by the user: it stays unlinked.
        let api = engine.linked_repos(&id).unwrap()[0].root_path.clone();
        engine.unlink_repo(&id, &api).unwrap();
        refresh(&engine, &id);
        assert_eq!(names(&engine, &id), ["web"]);
        engine.link_repo(&id, Path::new(&api)).unwrap();

        std::fs::remove_dir_all(shop.join("packages/web")).unwrap();
        assert!(refresh(&engine, &id));
        assert_eq!(names(&engine, &id), ["api"]);
    }

    #[test]
    fn folders_git_ignores_are_left_alone_and_crowds_are_not_copied_unasked() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(&tmp.path().join("data")).unwrap();
        let root = tmp.path().join("app");
        repo(&root);
        std::fs::write(root.join(".gitignore"), "cache/\n").unwrap();
        repo(&root.join("cache"));
        repo(&root.join("lib"));
        let id = engine.add_project(&root).unwrap().id;
        refresh(&engine, &id);
        assert_eq!(names(&engine, &id), ["lib"]);

        for n in 0..8 {
            repo(&root.join(format!("many-{n}")));
        }
        refresh(&engine, &id);
        assert_eq!(names(&engine, &id).len(), 9, "every one is listed");
        // More than a new chat takes by itself: it starts with none of them.
        git(&root, &["commit", "--allow-empty", "-qm", "one"]);
        let thread = engine
            .create_thread(&id, "t", crate::Isolation::Worktree)
            .unwrap();
        assert!(engine.thread_repos(&thread).unwrap().is_empty());
    }
}
