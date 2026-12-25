//! "Automatically pull": a project's clean default branch is fast-forwarded
//! after a fetch, unless an agent works there.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use perihelion_core::{ThreadId, ThreadStatus};

use crate::engine::{Engine, canonical};
use crate::error::Result;

/// The checkout a pull rewrites: all of the repository a project is in.
#[derive(Debug)]
pub struct Checkout {
    /// The chats that work in it, in the folder or in a linked repository.
    pub chats: Vec<ThreadId>,
    /// The folders of it that a git step may claim.
    pub folders: Vec<PathBuf>,
}

/// The canonical top level of the repository `dir` is in.
fn top_level(dir: &Path) -> PathBuf {
    canonical(
        &perihelion_git::Repo::discover(dir)
            .map_or_else(|_| dir.to_path_buf(), |repo| repo.root().to_path_buf()),
    )
}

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

    /// The checkout `root` is in, or `None` while a turn, a script or a
    /// terminal works in it. `terminals` are the folders with a busy one.
    /// Blocking: it runs git.
    pub fn quiet_checkout(&self, root: &Path, terminals: &[PathBuf]) -> Result<Option<Checkout>> {
        let top = top_level(root);
        let mut tops: HashMap<PathBuf, bool> = HashMap::new();
        let mut inside = |dir: &Path| {
            *tops.entry(dir.to_path_buf()).or_insert_with(|| {
                // A repository inside this one is another checkout.
                canonical(dir).starts_with(&top) && top_level(dir) == top
            })
        };
        let held = self.used_dirs();
        if terminals.iter().chain(&held).any(|dir| inside(dir)) {
            return Ok(None);
        }
        let mut checkout = Checkout {
            chats: Vec::new(),
            folders: vec![root.to_path_buf()],
        };
        for project in self.projects()? {
            let own = PathBuf::from(&project.root_path);
            if inside(&own) {
                checkout.folders.push(own);
            }
            for thread in self.threads(&project.id)? {
                let mut dirs: Vec<PathBuf> = self.workdir(&thread).into_iter().collect();
                dirs.extend(self.thread_repos(&thread)?.into_iter().map(|r| r.path));
                dirs.retain(|dir| inside(dir));
                if dirs.is_empty() {
                    continue;
                }
                if matches!(
                    thread.status,
                    ThreadStatus::Running | ThreadStatus::NeedsApproval
                ) {
                    return Ok(None);
                }
                checkout.chats.push(thread.id);
                checkout.folders.append(&mut dirs);
            }
        }
        checkout.folders.sort();
        checkout.folders.dedup();
        Ok(Some(checkout))
    }

    /// Fetches `root`'s origin and prunes; blocking.
    pub fn fetch_root(&self, root: &Path) -> Result<()> {
        let _use = self.use_folder(root)?;
        perihelion_git::fetch_origin(root)?;
        Ok(())
    }

    /// Fast-forwards `root`; `false` when it is left as it is. Blocking.
    pub fn auto_pull(&self, root: &Path) -> Result<bool> {
        if self.quiet_checkout(root, &[])?.is_none() {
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

    #[test]
    fn a_pull_waits_for_everything_that_works_in_the_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, clone) = (dir.path().join("origin"), dir.path().join("clone"));
        std::fs::create_dir_all(origin.join("web")).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        commit(&origin, "web/a");
        git(dir.path(), &["clone", "-q", "origin", "clone"]);
        let other = dir.path().join("other");
        std::fs::create_dir(&other).unwrap();
        git(&other, &["init", "-q", "-b", "main"]);
        commit(&other, "o");
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let root = engine.add_project(&clone).unwrap();
        let web = engine.add_project(&clone.join("web")).unwrap();
        let elsewhere = engine.add_project(&other).unwrap();
        engine.link_repo(&elsewhere.id, &clone).unwrap();
        commit(&origin, "two");
        let (top, sub) = (
            PathBuf::from(&root.root_path),
            PathBuf::from(&web.root_path),
        );
        engine.fetch_root(&top).unwrap();
        let head = || git(&clone, &["rev-parse", "HEAD"]);
        let before = head();

        // A chat of the folder below, of the whole, and one with the linked
        // repository.
        for (project, pulled) in [(&web, &top), (&root, &sub), (&elsewhere, &top)] {
            let mut thread = engine
                .create_thread(&project.id, "Busy", Isolation::ProjectRoot)
                .unwrap();
            thread.status = ThreadStatus::NeedsApproval;
            engine.store().update_thread(&thread).unwrap();
            assert!(!engine.auto_pull(pulled).unwrap(), "{}", project.root_path);
            thread.status = ThreadStatus::Idle;
            engine.store().update_thread(&thread).unwrap();
            let checkout = engine.quiet_checkout(pulled, &[]).unwrap().unwrap();
            assert!(checkout.chats.contains(&thread.id));
        }
        // A script or a terminal anywhere in it.
        let held = engine.use_folder(&sub).unwrap();
        assert!(!engine.auto_pull(&top).unwrap());
        drop(held);
        assert!(
            engine
                .quiet_checkout(&top, std::slice::from_ref(&sub))
                .unwrap()
                .is_none()
        );
        assert!(
            engine
                .quiet_checkout(&top, std::slice::from_ref(&other))
                .unwrap()
                .is_some()
        );
        assert_eq!(head(), before);

        assert!(engine.auto_pull(&sub).unwrap());
        assert_eq!(head(), git(&origin, &["rev-parse", "HEAD"]));
    }
}
