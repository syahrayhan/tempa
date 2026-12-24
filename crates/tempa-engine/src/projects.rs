//! Ways a project comes into Tempa beyond opening a folder, and what Tempa
//! remembers about each one.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use tempa_core::Project;
use tempa_git::CloneProgress;

use crate::engine::Engine;
use crate::error::{Error, Result};

/// `path` as typed, with a leading `~/` expanded.
pub fn expand_home(path: &str) -> PathBuf {
    let path = path.trim();
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// Where a clone of `url` goes unless the user picks somewhere else.
pub fn default_clone_destination(url: &str) -> String {
    format!("~/{}", tempa_git::clone_folder_name(url))
}

impl Engine {
    /// Clones `url` into `destination` (`~/` allowed) and adds it as a
    /// project. `cancel` stops git; a clone that fails or is cancelled
    /// removes only what it made.
    pub fn clone_project(
        &self,
        url: &str,
        destination: &str,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(CloneProgress),
    ) -> Result<Project> {
        let url = tempa_git::parse_clone_url(url)?;
        let destination = expand_home(destination);
        if !destination.is_absolute() {
            return Err(Error::Invalid(
                "Choose a full path for the folder.".to_owned(),
            ));
        }
        tempa_git::clone_repository(&url, &destination, cancel, on_progress)?;
        self.add_project(Path::new(&destination))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Tempa",
                "-c",
                "user.email=t@example.invalid",
            ])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn a_clone_becomes_a_project() {
        let origin = tempfile::tempdir().unwrap();
        git(origin.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(origin.path().join("a"), "a").unwrap();
        git(origin.path(), &["add", "."]);
        git(origin.path(), &["commit", "-q", "-m", "a"]);
        let data = tempfile::tempdir().unwrap();
        let to = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let destination = to.path().join("copy");
        let project = engine
            .clone_project(
                &origin.path().to_string_lossy(),
                &destination.to_string_lossy(),
                &AtomicBool::new(false),
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(project.name, "copy");
        assert!(destination.join("a").is_file());
        let relative = engine.clone_project(
            "https://host/o/r",
            "somewhere",
            &AtomicBool::new(false),
            &mut |_| {},
        );
        assert!(relative.is_err());
        assert_eq!(default_clone_destination("https://host/o/r.git"), "~/r");
    }
}
