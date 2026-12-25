//! "Add to PATH" of the Welcome page: a `perihelion` link in `~/.local/bin` and one
//! line in the shell's startup file, as T3 Code does for `t3`. Nothing that is
//! already there is replaced.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// What one press adds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliPath {
    exe: PathBuf,
    link: PathBuf,
    /// The startup file and its line; `None` when the folder is on `PATH`.
    profile: Option<(PathBuf, &'static str)>,
    home: PathBuf,
}

/// What Settings says about the `perihelion` command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliCommand {
    /// The link at `link` runs this app.
    Installed { link: PathBuf },
    /// One press adds it.
    Missing(CliPath),
    /// Another file has the name, or the shell is unknown.
    Blocked,
}

impl CliCommand {
    pub fn state(
        exe: &Path,
        home: &Path,
        path: &OsStr,
        var: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let link = home.join(".local/bin/perihelion");
        if std::fs::read_link(&link).is_ok_and(|target| target == exe) {
            return Self::Installed { link };
        }
        CliPath::plan(exe, home, path, var).map_or(Self::Blocked, Self::Missing)
    }

    /// Removes the link, only while it is the one to `exe`. The line in the
    /// shell's file stays: other programs use that folder.
    pub fn remove(exe: &Path, home: &Path) -> Result<()> {
        let link = home.join(".local/bin/perihelion");
        if !std::fs::read_link(&link).is_ok_and(|target| target == exe) {
            return Ok(());
        }
        std::fs::remove_file(&link)
            .map_err(|e| Error::io(format!("removing {}", link.display()), e))
    }
}

impl CliPath {
    /// The link this adds and the program it runs.
    pub fn links(&self) -> (&Path, &Path) {
        (&self.link, &self.exe)
    }

    /// `None` when there is nothing to offer: `perihelion` already runs, another
    /// file has the name, or the shell is not one Perihelion writes for.
    pub fn plan(
        exe: &Path,
        home: &Path,
        path: &OsStr,
        var: &dyn Fn(&str) -> Option<String>,
    ) -> Option<Self> {
        if cfg!(windows) || std::env::split_paths(path).any(|dir| dir.join("perihelion").exists()) {
            return None;
        }
        let folder = home.join(".local/bin");
        let link = folder.join("perihelion");
        if link.symlink_metadata().is_ok()
            && std::fs::read_link(&link).ok().as_deref() != Some(exe)
            && !stale(&link)
        {
            return None;
        }
        let profile = if std::env::split_paths(path).any(|dir| dir == folder) {
            None
        } else {
            Some(Self::profile(home, var)?)
        };
        Some(Self {
            exe: exe.to_owned(),
            link,
            profile,
            home: home.to_owned(),
        })
    }

    fn profile(
        home: &Path,
        var: &dyn Fn(&str) -> Option<String>,
    ) -> Option<(PathBuf, &'static str)> {
        let shell = var("SHELL")?;
        let set = |name: &str| var(name).map(PathBuf::from).filter(|dir| dir.is_absolute());
        match Path::new(&shell).file_name()?.to_str()? {
            "zsh" => Some((
                set("ZDOTDIR")
                    .unwrap_or_else(|| home.to_owned())
                    .join(".zshrc"),
                r#"export PATH="$PATH:$HOME/.local/bin""#,
            )),
            // macOS bash reads only the first of several files; none is safe to add.
            "bash" if !cfg!(target_os = "macos") => Some((
                home.join(".bashrc"),
                r#"export PATH="$PATH:$HOME/.local/bin""#,
            )),
            "fish" => Some((
                set("XDG_CONFIG_HOME")
                    .unwrap_or_else(|| home.join(".config"))
                    .join("fish/config.fish"),
                "fish_add_path --append --path $HOME/.local/bin",
            )),
            _ => None,
        }
    }

    /// The startup file the line goes in, as the user would write it.
    pub fn file(&self) -> Option<String> {
        let (file, _) = self.profile.as_ref()?;
        Some(match file.strip_prefix(&self.home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => file.display().to_string(),
        })
    }

    /// Makes the link and adds the line, each only when missing.
    #[cfg(unix)]
    pub fn apply(&self) -> Result<()> {
        use std::io::Write as _;
        let io = |what: &Path| {
            let what = format!("adding {}", what.display());
            move |e| Error::io(what, e)
        };
        if std::fs::read_link(&self.link).ok().as_ref() != Some(&self.exe) {
            if let Some(folder) = self.link.parent() {
                std::fs::create_dir_all(folder).map_err(io(folder))?;
            }
            if stale(&self.link) {
                std::fs::remove_file(&self.link).map_err(io(&self.link))?;
            }
            // Fails on anything else of that name.
            std::os::unix::fs::symlink(&self.exe, &self.link).map_err(io(&self.link))?;
        }
        let Some((file, line)) = &self.profile else {
            return Ok(());
        };
        let text = match std::fs::read(file) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(io(file)(e)),
        };
        if text.lines().any(|written| written.trim() == *line) {
            return Ok(());
        }
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder).map_err(io(folder))?;
        }
        std::fs::File::options()
            .append(true)
            .create(true)
            .open(file)
            .and_then(|mut file| write!(file, "\n# Added by Perihelion\n{line}\n"))
            .map_err(io(file))
    }

    #[cfg(not(unix))]
    pub fn apply(&self) -> Result<()> {
        Err(Error::Invalid(
            "Perihelion cannot change PATH on this system.".into(),
        ))
    }
}

/// A link left by a Perihelion that has since been moved or removed.
fn stale(link: &Path) -> bool {
    !link.exists()
        && std::fs::read_link(link).is_ok_and(|target| {
            target.file_name().is_some_and(|name| {
                name.to_string_lossy()
                    .to_lowercase()
                    .starts_with("perihelion")
            })
        })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn zsh(name: &str) -> Option<String> {
        (name == "SHELL").then(|| "/bin/zsh".to_owned())
    }

    #[test]
    fn the_link_and_the_line_are_added_once_and_nothing_is_replaced() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let exe = home.join("app/perihelion-bin");
        std::fs::write(home.join(".zshrc"), "alias a=b").unwrap();
        let plan = CliPath::plan(&exe, home, OsStr::new("/usr/bin"), &zsh).unwrap();
        assert_eq!(plan.file().as_deref(), Some("~/.zshrc"));
        plan.apply().unwrap();
        plan.apply().unwrap();
        let written = std::fs::read_to_string(home.join(".zshrc")).unwrap();
        assert_eq!(
            written,
            "alias a=b\n# Added by Perihelion\nexport PATH=\"$PATH:$HOME/.local/bin\"\n"
        );
        assert_eq!(
            std::fs::read_link(home.join(".local/bin/perihelion")).unwrap(),
            exe
        );

        // Another program of the same name is left alone.
        std::fs::remove_file(home.join(".local/bin/perihelion")).unwrap();
        std::fs::write(home.join(".local/bin/perihelion"), "mine").unwrap();
        assert_eq!(
            CliPath::plan(&exe, home, OsStr::new("/usr/bin"), &zsh),
            None
        );
    }

    #[test]
    fn only_a_link_to_a_perihelion_that_is_gone_is_replaced() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let exe = home.join("app/perihelion");
        let link = home.join(".local/bin/perihelion");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        let plan = || CliPath::plan(&exe, home, OsStr::new("/usr/bin"), &zsh);
        let point_at = |target: &Path| {
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(target, &link).unwrap();
        };
        point_at(&home.join("gone/other-program"));
        assert_eq!(plan(), None);
        std::fs::write(home.join("perihelion-other"), "").unwrap();
        point_at(&home.join("perihelion-other"));
        assert_eq!(plan(), None);
        point_at(&home.join("gone/Perihelion-1.0.AppImage"));
        plan().unwrap().apply().unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), exe);
    }

    #[test]
    fn the_command_is_shown_installed_and_only_our_link_is_removed() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let exe = home.join("app/perihelion-bin");
        let state = || CliCommand::state(&exe, home, OsStr::new("/usr/bin"), &zsh);
        let CliCommand::Missing(plan) = state() else {
            panic!("nothing is there yet");
        };
        plan.apply().unwrap();
        let link = home.join(".local/bin/perihelion");
        assert_eq!(state(), CliCommand::Installed { link: link.clone() });
        CliCommand::remove(&home.join("other"), home).unwrap();
        assert!(link.symlink_metadata().is_ok(), "not ours, so it stays");
        CliCommand::remove(&exe, home).unwrap();
        assert!(link.symlink_metadata().is_err());
    }

    #[test]
    fn nothing_is_offered_for_another_shell_or_when_perihelion_runs_already() {
        let home = tempfile::tempdir().unwrap();
        let exe = home.path().join("perihelion-bin");
        let tcsh = |name: &str| (name == "SHELL").then(|| "/bin/tcsh".to_owned());
        assert_eq!(
            CliPath::plan(&exe, home.path(), OsStr::new("/usr/bin"), &tcsh),
            None
        );
        let other = home.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("perihelion"), "").unwrap();
        assert_eq!(
            CliPath::plan(&exe, home.path(), other.as_os_str(), &zsh),
            None
        );
    }
}
