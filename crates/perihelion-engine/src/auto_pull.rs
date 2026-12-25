//! "Automatically pull": a project's clean default branch is fast-forwarded
//! after a fetch, unless an agent works there.

use std::path::{Path, PathBuf};

use perihelion_core::ThreadStatus;

use crate::engine::Engine;
use crate::error::Result;

impl Engine {
    /// The folders of the projects that are pulled by themselves.
    pub fn auto_pull_roots(&self) -> Result<Vec<PathBuf>> {
        let everywhere = self.settings()?.auto_pull;
        let mut roots = Vec::new();
        for project in self.projects()? {
            let root = PathBuf::from(&project.root_path);
            let own = self.project_defaults(&project.id)?.auto_pull;
            if own.unwrap_or(everywhere) && !roots.contains(&root) {
                roots.push(root);
            }
        }
        Ok(roots)
    }

    fn agent_works_in(&self, root: &Path) -> Result<bool> {
        for project in self.projects()? {
            for thread in self.threads(&project.id)? {
                if matches!(
                    thread.status,
                    ThreadStatus::Running | ThreadStatus::NeedsApproval
                ) && self
                    .workdir(&thread)
                    .is_ok_and(|dir| Path::new(&dir) == root)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Fetches `root`'s origin and prunes; blocking.
    pub fn fetch_root(&self, root: &Path) -> Result<()> {
        let _use = self.use_folder(root)?;
        perihelion_git::fetch_origin(root)?;
        Ok(())
    }

    /// Fast-forwards `root`; `false` when it is left as it is. Blocking.
    pub fn auto_pull(&self, root: &Path) -> Result<bool> {
        if self.agent_works_in(root)? {
            return Ok(false);
        }
        let _use = self.use_folder(root)?;
        Ok(perihelion_git::auto_pull(root)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Isolation, ProjectDefaults};

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=P", "-c", "user.email=p@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn commit(dir: &Path, name: &str) {
        std::fs::write(dir.join(name), name).unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-qm", name]);
    }

    #[test]
    fn only_a_clean_default_branch_nobody_works_in_is_pulled() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, clone) = (dir.path().join("origin"), dir.path().join("clone"));
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        commit(&origin, "one");
        git(dir.path(), &["clone", "-q", "origin", "clone"]);
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let project = engine.add_project(&clone).unwrap();
        let root = PathBuf::from(&project.root_path);
        assert!(engine.auto_pull_roots().unwrap().is_empty());
        let own = ProjectDefaults {
            auto_pull: Some(true),
            ..Default::default()
        };
        engine.save_project_defaults(&project.id, &own).unwrap();
        assert_eq!(
            engine.auto_pull_roots().unwrap(),
            std::slice::from_ref(&root)
        );
        engine.update_settings(|s| s.auto_pull = true).unwrap();
        let off = ProjectDefaults {
            auto_pull: Some(false),
            ..Default::default()
        };
        engine.save_project_defaults(&project.id, &off).unwrap();
        assert!(engine.auto_pull_roots().unwrap().is_empty());

        commit(&origin, "two");
        engine.fetch_root(&root).unwrap();
        let head = || git(&clone, &["rev-parse", "HEAD"]);
        let before = head();
        // A change of any kind, another branch, a detached head, a running chat.
        std::fs::write(clone.join("scratch"), "x").unwrap();
        assert!(!engine.auto_pull(&root).unwrap());
        std::fs::remove_file(clone.join("scratch")).unwrap();
        git(&clone, &["checkout", "-qb", "side"]);
        assert!(!engine.auto_pull(&root).unwrap());
        git(&clone, &["checkout", "-q", "--detach", "main"]);
        assert!(!engine.auto_pull(&root).unwrap());
        git(&clone, &["checkout", "-q", "main"]);
        let mut thread = engine
            .create_thread(&project.id, "Busy", Isolation::ProjectRoot)
            .unwrap();
        thread.status = ThreadStatus::Running;
        engine.store().update_thread(&thread).unwrap();
        assert!(!engine.auto_pull(&root).unwrap());
        assert_eq!(head(), before);
        thread.status = ThreadStatus::Idle;
        engine.store().update_thread(&thread).unwrap();

        assert!(engine.auto_pull(&root).unwrap());
        assert_eq!(head(), git(&origin, &["rev-parse", "HEAD"]));
        assert!(!engine.auto_pull(&root).unwrap());
        // Commits of its own: no merge and no rebase.
        commit(&clone, "mine");
        commit(&origin, "three");
        engine.fetch_root(&root).unwrap();
        let before = head();
        assert!(!engine.auto_pull(&root).unwrap());
        assert_eq!(head(), before);
    }
}
