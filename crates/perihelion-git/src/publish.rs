//! Starting a repository and putting one on GitHub for the first time.

use std::path::Path;

use crate::git::{Git, LONG_TIMEOUT, NETWORK_TIMEOUT, head_sha};
use crate::pr::{cli_failed, run_cli_on_chosen_host};
use crate::{Error, Result};

/// `git init` in `dir`, on the user's `init.defaultBranch`, else `main`.
pub fn init_repository(dir: &Path) -> Result<()> {
    let configured = Git::new(dir, ["config", "--get", "init.defaultBranch"])
        .allow_exit(1)
        .run()?
        .text();
    let branch = if configured.is_empty() {
        "main"
    } else {
        &configured
    };
    Git::new(dir, ["init", "--quiet"])
        .arg(format!("--initial-branch={branch}"))
        .run()?;
    Ok(())
}

/// Makes the new folder `dir` a repository with a README and a first commit.
///
/// Returns why the commit failed (no identity, a signing key that is locked)
/// instead of failing: the project is still usable without it.
pub fn scaffold_repository(dir: &Path, readme: &str) -> Result<Option<String>> {
    init_repository(dir)?;
    std::fs::write(dir.join("README.md"), readme)?;
    // Named and forced, so a global ignore rule can't drop it.
    Git::new(dir, ["add", "--force", "--", "README.md"])
        .config("core.safecrlf=false")
        .run()?;
    let commit = Git::new(dir, ["commit", "--quiet", "-m", "Initial commit"])
        .timeout(LONG_TIMEOUT)
        .run();
    Ok(commit.err().map(|error| commit_failure(&error.to_string())))
}

fn commit_failure(said: &str) -> String {
    let identity = [
        "identity unknown",
        "tell me who you are",
        "no email was given",
    ];
    let lower = said.to_lowercase();
    if identity.iter().any(|sign| lower.contains(sign)) {
        return "Git has no name or email on this machine. Set user.name and user.email, then commit."
            .to_owned();
    }
    said.lines()
        .rfind(|line| !line.trim().is_empty())
        .unwrap_or("Git could not make the first commit.")
        .trim()
        .to_owned()
}

/// A repository name `gh repo create` takes: `name` or `owner/name`.
fn valid_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    parts.len() <= 2
        && parts.iter().all(|part| {
            !part.is_empty()
                && !part.starts_with(['-', '.'])
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
}

/// Creates the GitHub repository `name` from the repository at `dir` with the
/// `gh` program, adds it as `origin` and pushes the current branch.
///
/// An existing `origin` is never replaced.
///
/// # Errors
/// [`Error::InvalidInput`] for a bad name, an `origin` that already exists, a
/// repository without commits, and when `gh` or the push fails.
pub fn publish_repository(dir: &Path, name: &str, private: bool, gh: &str) -> Result<()> {
    if !valid_name(name) {
        return Err(Error::InvalidInput(
            "Use letters, numbers, dots, dashes and underscores, as name or owner/name.".into(),
        ));
    }
    if Git::new(dir, ["remote", "get-url", "origin"]).run().is_ok() {
        return Err(Error::InvalidInput(
            "This repository already has an origin remote.".into(),
        ));
    }
    if head_sha(dir)?.is_none() {
        return Err(Error::InvalidInput(
            "Make a first commit before publishing.".into(),
        ));
    }
    // The full ref: a tag of the branch's name makes the short form `heads/name`.
    let head = Git::new(dir, ["symbolic-ref", "--quiet", "HEAD"])
        .allow_exit(1)
        .run()?;
    if head.code != 0 {
        return Err(Error::InvalidInput(
            "Check out a branch before publishing.".into(),
        ));
    }
    let head_ref = head.text();
    let visibility = if private { "--private" } else { "--public" };
    let args = [
        "repo",
        "create",
        name,
        visibility,
        "--source=.",
        "--remote=origin",
    ]
    .map(str::to_owned);
    let Some(out) = run_cli_on_chosen_host(dir, gh, &args, NETWORK_TIMEOUT)? else {
        return Err(Error::InvalidInput(
            "The GitHub CLI (gh) isn't installed. Install it and run gh auth login.".into(),
        ));
    };
    if out.code != Some(0) {
        return Err(cli_failed("gh", "repo create", &out));
    }
    // Not `push_branch`: a branch that already tracks another remote would go
    // there and leave the new repository empty.
    let pushed = Git::new(dir, ["push", "--porcelain", "-u", "origin"])
        .arg(format!("{head_ref}:{head_ref}"))
        .timeout(NETWORK_TIMEOUT)
        .run();
    pushed.map_err(|error| {
        Error::InvalidInput(format!(
            "Created {name} and added it as origin, but the push failed. Fix the problem, then push again. {}",
            crate::clone::redact(&error.to_string())
        ))
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_names() {
        for name in ["harbor", "me/harbor-api", "a_b.c"] {
            assert!(valid_name(name), "{name}");
        }
        for name in ["", "-x", "a/b/c", "a b", "../x", "x;rm", "/x"] {
            assert!(!valid_name(name), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_tag_named_like_the_branch_does_not_stop_the_push() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let (work, bare, gh) = (
            tmp.path().join("work"),
            tmp.path().join("bare.git"),
            tmp.path().join("gh"),
        );
        std::fs::create_dir(&work).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            Git::new(dir, args.iter().copied())
                .config("user.name=Perihelion")
                .config("user.email=perihelion@example.invalid")
                .config("commit.gpgsign=false")
                .config("tag.gpgsign=false")
                .run()
                .unwrap()
                .text()
        };
        git(&work, &["init", "-q", "-b", "v1"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "first"]);
        git(&work, &["tag", "v1"]);
        git(tmp.path(), &["init", "-q", "--bare", "bare.git"]);
        // Stands in for `gh repo create`, which adds the remote.
        std::fs::write(
            &gh,
            format!("#!/bin/sh\ngit remote add origin '{}'\n", bare.display()),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        publish_repository(&work, "harbor", true, gh.to_str().unwrap()).unwrap();
        assert_eq!(
            git(&bare, &["rev-parse", "refs/heads/v1"]),
            git(&work, &["rev-parse", "HEAD"])
        );
    }

    #[cfg(unix)]
    #[test]
    fn publishing_goes_to_the_host_the_user_chose() {
        use std::os::unix::fs::PermissionsExt as _;
        // `GH_HOST` is the whole process's, so the test starts itself again with it set.
        const DIR: &str = "PERIHELION_PUBLISH_HOST";
        if let Some(tmp) = std::env::var_os(DIR) {
            let tmp = std::path::PathBuf::from(tmp);
            let (work, gh) = (tmp.join("work"), tmp.join("gh"));
            std::fs::create_dir(&work).unwrap();
            init_repository(&work).unwrap();
            Git::new(&work, ["commit", "-q", "--allow-empty", "-m", "first"])
                .config("user.name=Perihelion")
                .config("user.email=perihelion@example.invalid")
                .config("commit.gpgsign=false")
                .run()
                .unwrap();
            Git::new(&tmp, ["init", "-q", "--bare", "bare.git"])
                .run()
                .unwrap();
            let script = format!(
                "#!/bin/sh\nprintf '%s' \"$GH_HOST\" > '{0}/host'\ngit remote add origin '{0}/bare.git'\n",
                tmp.display()
            );
            std::fs::write(&gh, script).unwrap();
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
            publish_repository(&work, "harbor", true, gh.to_str().unwrap()).unwrap();
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "publish::tests::publishing_goes_to_the_host_the_user_chose",
            ])
            .env(DIR, tmp.path())
            .env("GH_HOST", "ghe.example.invalid")
            .status()
            .unwrap();
        assert!(status.success());
        let host = std::fs::read_to_string(tmp.path().join("host")).unwrap();
        assert_eq!(host, "ghe.example.invalid");
    }

    #[test]
    fn a_missing_identity_is_explained() {
        assert!(commit_failure("Author identity unknown\n...").contains("user.email"));
        assert_eq!(commit_failure("a\nfatal: no\n"), "fatal: no");
    }
}
