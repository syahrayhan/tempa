//! Ways a project comes into Perihelion beyond opening a folder, and what Perihelion
//! remembers about each one.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use perihelion_core::Project;
use perihelion_git::CloneProgress;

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

/// Where a clone of `url` goes unless the user picks somewhere else: under
/// `base` (the home folder when empty, and a bare relative one is under it),
/// in `<host>/<owner>/<repo>` with `host_folders`.
pub fn default_clone_destination(url: &str, base: &str, host_folders: bool) -> String {
    let base = base.trim();
    let base = match base {
        "" => "~".to_owned(),
        _ if base == "~" || base.starts_with("~/") || Path::new(base).is_absolute() => {
            base.to_owned()
        }
        _ => format!("~/{base}"),
    };
    let folder = host_folders
        .then(|| perihelion_git::clone_repository_path(url))
        .flatten()
        .unwrap_or_else(|| perihelion_git::clone_folder_name(url));
    format!("{}/{folder}", base.trim_end_matches('/'))
}

/// A project made from a name, and what did not work along the way.
#[derive(Clone, Debug)]
pub struct NewProject {
    pub project: Project,
    /// The first commit or the GitHub repository failed; the project exists.
    pub warnings: Vec<String>,
}

/// Longest folder name made from a project name.
const FOLDER_NAME_CHARS: usize = 64;
/// How many `name`, `name-2`... folders are tried.
const FOLDER_ATTEMPTS: usize = 100;

/// The folder of a new project called `name`.
pub fn project_folder_name(name: &str) -> String {
    let mut slug = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.truncate(FOLDER_NAME_CHARS);
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "project".to_owned()
    } else {
        slug.to_owned()
    }
}

impl Engine {
    /// The folder new projects are made in.
    pub fn new_projects_root(&self) -> PathBuf {
        self.data_dir().join("projects")
    }

    /// Makes the project called `name`: a folder, `git init`, a README and a
    /// first commit. With `publish_with` (the `gh` program) it also creates a
    /// private GitHub repository; only the user's explicit choice passes it.
    pub fn create_new_project(&self, name: &str, publish_with: Option<&str>) -> Result<NewProject> {
        let name = name.trim();
        if name.is_empty() || name.chars().any(char::is_control) || name.len() > 128 {
            return Err(Error::Invalid("Enter a project name.".to_owned()));
        }
        let folder = self.claim_project_folder(&project_folder_name(name))?;
        let readme = format!("# {name}\n\nCreated in Perihelion.\n");
        let made = perihelion_git::scaffold_repository(&folder, &readme)
            .map_err(Error::from)
            .and_then(|commit_error| {
                let mut project = self.add_project(&folder)?;
                project.name = name.to_owned();
                self.store().upsert_project(&project)?;
                Ok((project, commit_error))
            });
        let (project, commit_error) = match made {
            Ok(made) => made,
            Err(error) => {
                // `claim_project_folder` made it, so it is ours to remove.
                let _ = std::fs::remove_dir_all(&folder);
                return Err(error);
            }
        };
        let mut warnings: Vec<String> = commit_error.into_iter().collect();
        if let Some(gh) = publish_with {
            let repository = folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if let Err(error) = perihelion_git::publish_repository(&folder, &repository, true, gh) {
                warnings.push(format!("Couldn't publish it to GitHub: {error}"));
            }
        }
        Ok(NewProject { project, warnings })
    }

    /// A new, empty folder for `slug` that no project owns.
    fn claim_project_folder(&self, slug: &str) -> Result<PathBuf> {
        let root = self.new_projects_root();
        std::fs::create_dir_all(&root)
            .map_err(|e| Error::io(format!("creating {}", root.display()), e))?;
        let root = root
            .canonicalize()
            .map_err(|e| Error::io(format!("opening {}", root.display()), e))?;
        let owned: Vec<String> = self
            .projects()?
            .into_iter()
            .map(|project| project.root_path)
            .collect();
        for attempt in 1..=FOLDER_ATTEMPTS {
            let folder = match attempt {
                1 => root.join(slug),
                _ => root.join(format!("{slug}-{attempt}")),
            };
            // A project whose folder was deleted still owns its path.
            if owned.iter().any(|path| Path::new(path) == folder) {
                continue;
            }
            match std::fs::create_dir(&folder) {
                Ok(()) => return Ok(folder),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(Error::io(format!("creating {}", folder.display()), e)),
            }
        }
        Err(Error::Invalid(format!(
            "Every folder name for \"{slug}\" is taken."
        )))
    }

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
        let url = perihelion_git::parse_clone_url(url)?;
        let destination = expand_home(destination);
        if !destination.is_absolute() {
            return Err(Error::Invalid(
                "Choose a full path for the folder.".to_owned(),
            ));
        }
        perihelion_git::clone_repository(&url, &destination, cancel, on_progress)?;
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
                "user.name=Perihelion",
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
    fn a_new_project_gets_a_folder_readme_and_commit() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let made = engine.create_new_project("My App!", None).unwrap();
        let folder = PathBuf::from(&made.project.root_path);
        assert_eq!(made.project.name, "My App!");
        assert!(folder.ends_with("projects/my-app"));
        assert!(folder.join(".git").is_dir());
        let readme = std::fs::read_to_string(folder.join("README.md")).unwrap();
        assert_eq!(readme, "# My App!\n\nCreated in Perihelion.\n");
        // Without an identity the commit is a warning, never a failure.
        let committed = perihelion_git::Repo::discover(&folder)
            .unwrap()
            .head_commit()
            .unwrap()
            .is_some();
        assert_eq!(committed, made.warnings.is_empty(), "{:?}", made.warnings);
        let second = engine.create_new_project("my app", None).unwrap();
        assert!(second.project.root_path.ends_with("my-app-2"));
        assert!(engine.create_new_project("  ", None).is_err());
    }

    /// A `gh` that records its calls and adds `remote` as origin.
    #[cfg(unix)]
    fn fake_gh(tools: &Path, remote: &Path) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        let gh = tools.join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}/calls'\ngit remote add origin '{}'\n",
                tools.display(),
                remote.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        gh.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    #[test]
    fn publishing_pushes_to_the_new_repository_not_the_tracked_one() {
        let data = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let [other, new] = ["other.git", "new.git"].map(|name| {
            git(tools.path(), &["init", "-q", "--bare", name]);
            tools.path().join(name)
        });
        let engine = Engine::in_memory(data.path()).unwrap();
        let made = engine.create_new_project("harbor", None).unwrap();
        let folder = PathBuf::from(&made.project.root_path);
        git(&folder, &["commit", "-q", "--allow-empty", "-m", "first"]);
        git(
            &folder,
            &["remote", "add", "other", &other.to_string_lossy()],
        );
        git(&folder, &["push", "-q", "-u", "other", "HEAD"]);
        git(&folder, &["commit", "-q", "--allow-empty", "-m", "second"]);

        let gh = fake_gh(tools.path(), &new);
        perihelion_git::publish_repository(&folder, "harbor", true, &gh).unwrap();
        let log = |remote: &Path| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(remote)
                .args(["log", "--all", "--format=%s"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        assert!(log(&new).contains("second"));
        assert!(!log(&other).contains("second"));
    }

    #[cfg(unix)]
    #[test]
    fn publishing_a_detached_head_creates_nothing() {
        let data = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let made = engine.create_new_project("harbor", None).unwrap();
        let folder = PathBuf::from(&made.project.root_path);
        git(&folder, &["commit", "-q", "--allow-empty", "-m", "first"]);
        git(&folder, &["checkout", "-q", "--detach"]);

        let gh = fake_gh(tools.path(), &tools.path().join("new.git"));
        assert!(perihelion_git::publish_repository(&folder, "harbor", true, &gh).is_err());
        assert!(!tools.path().join("calls").exists());
    }

    #[cfg(unix)]
    #[test]
    fn publishing_uses_the_gh_program_and_never_replaces_origin() {
        use std::os::unix::fs::PermissionsExt as _;
        let data = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let remote = tools.path().join("remote.git");
        git(tools.path(), &["init", "-q", "--bare", "remote.git"]);
        // Stands in for `gh repo create ... --source=. --remote=origin`.
        let gh = tools.path().join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}/calls'\ngit remote add origin '{}'\n",
                tools.path().display(),
                remote.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let made = engine.create_new_project("harbor", None).unwrap();
        let folder = PathBuf::from(&made.project.root_path);
        git(&folder, &["commit", "-q", "--allow-empty", "-m", "ours"]);
        let gh = gh.to_string_lossy().into_owned();
        perihelion_git::publish_repository(&folder, "harbor", true, &gh).unwrap();
        let calls = std::fs::read_to_string(tools.path().join("calls")).unwrap();
        assert_eq!(
            calls.trim(),
            "repo create harbor --private --source=. --remote=origin"
        );
        let pushed = std::process::Command::new("git")
            .arg("-C")
            .arg(&remote)
            .args(["log", "--all", "--oneline"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&pushed.stdout).contains("ours"));
        let again = perihelion_git::publish_repository(&folder, "harbor", true, &gh);
        assert!(
            again
                .unwrap_err()
                .to_string()
                .contains("already has an origin")
        );
        assert_eq!(
            std::fs::read_to_string(tools.path().join("calls")).unwrap(),
            calls
        );
        let missing = engine
            .create_new_project("offline", Some("/no/such/gh"))
            .unwrap();
        assert!(
            missing.warnings.iter().any(|w| w.contains("GitHub")),
            "{:?}",
            missing.warnings
        );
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
        assert_eq!(
            default_clone_destination("https://host/o/r.git", "", false),
            "~/r"
        );
        for (base, host_folders, to) in [
            ("", true, "~/host/o/r"),
            ("code/", false, "~/code/r"),
            ("/srv/src", true, "/srv/src/host/o/r"),
            ("~", false, "~/r"),
        ] {
            let url = "https://host/o/r.git";
            assert_eq!(default_clone_destination(url, base, host_folders), to);
        }
    }
}
