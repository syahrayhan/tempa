//! The demo project: a tiny Rust repository to try an agent on.

use std::path::Path;
use std::process::Command;

use perihelion_core::Project;

use crate::engine::Engine;
use crate::error::{Error, Result};

const LIB_RS: &str = r#"//! A tiny demo library created by Perihelion.

/// Adds two numbers.
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

/// Returns a friendly greeting for `name`.
pub fn greet(name: &str) -> String {
    format!("Hello, {name}!")
}

/// Returns the largest value of `values`, or `None` when it is empty.
pub fn largest(values: &[i32]) -> Option<i32> {
    values.iter().copied().max()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {
        assert_eq!(add(2, 3), 5);
    }

    #[test]
    fn greets() {
        assert_eq!(greet("Perihelion"), "Hello, Perihelion!");
    }

    #[test]
    fn finds_the_largest() {
        assert_eq!(largest(&[3, 9, 4]), Some(9));
        assert_eq!(largest(&[]), None);
    }
}
"#;

const AGENTS_MD: &str = "# Demo project\n\n\
This is a tiny Rust library that Perihelion created so you can try an agent safely.\n\n\
- Keep functions small and document them.\n\
- Run `cargo test` before you finish.\n";

impl Engine {
    /// Writes a tiny Rust repository into `dir` (`Cargo.toml`, `src/lib.rs`
    /// with three functions, `AGENTS.md`), runs `git init`, makes the initial
    /// commit with a local identity and adds the directory as a project.
    pub fn create_demo_project(&self, dir: &Path) -> Result<Project> {
        let src = dir.join("src");
        std::fs::create_dir_all(&src)
            .map_err(|e| Error::io(format!("creating {}", src.display()), e))?;
        let write = |path: std::path::PathBuf, text: &str| {
            std::fs::write(&path, text)
                .map_err(|e| Error::io(format!("writing {}", path.display()), e))
        };
        write(dir.join("Cargo.toml"), &cargo_toml(dir))?;
        write(src.join("lib.rs"), LIB_RS)?;
        write(dir.join("AGENTS.md"), AGENTS_MD)?;

        git(dir, &["init", "--quiet"])?;
        // Name the branch explicitly so the result does not depend on the
        // user's `init.defaultBranch`.
        git(dir, &["symbolic-ref", "HEAD", "refs/heads/main"])?;
        git(dir, &["add", "-A"])?;
        let committed = git(dir, &["commit", "--quiet", "-m", "Initial commit"]);
        if let Err(error) = committed
            && perihelion_git::Repo::discover(dir)?
                .head_commit()?
                .is_none()
        {
            return Err(error);
        }
        self.add_project(dir)
    }
}

fn cargo_toml(dir: &Path) -> String {
    let raw = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut name: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit() || c == '-') {
        name.insert_str(0, "demo-");
    }
    format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n"
    )
}

/// Runs git in `dir` with a fixed local identity, no hooks and no signing,
/// whatever the user's configuration says.
fn git(dir: &Path, args: &[&str]) -> Result<()> {
    let hooks = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Perihelion",
            "-c",
            "user.email=perihelion@localhost",
            "-c",
            "commit.gpgsign=false",
            "-c",
        ])
        .arg(format!("core.hooksPath={hooks}"))
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::Git(perihelion_git::Error::GitNotFound)
            } else {
                Error::io("running git", e)
            }
        })?;
    if output.status.success() {
        return Ok(());
    }
    Err(Error::Git(perihelion_git::Error::Git {
        command: args.join(" "),
        status: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    }))
}
