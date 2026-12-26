use std::process::Command;

use perihelion_git::{asks_to_push, pre_push_hook};

#[test]
fn pushes_are_told_from_other_commands() {
    for yes in [
        "git push",
        "`git push -u origin x`",
        "cd a && git -C b push",
        "GIT_SSH=x /usr/bin/git push",
        "gh pr create --fill",
        "glab mr create",
        "gh -R o/r pr create",
        "gh pr --repo o/r create --fill",
        "gh pr new",
        "glab mr new",
        "env git push",
        "env -u A B=1 /usr/bin/git -C b push",
        "sudo git push",
    ] {
        assert!(asks_to_push(yes), "{yes}");
    }
    for no in [
        "git stash push",
        "git log --grep push",
        "echo git push",
        "gh pr view",
        "npm run push",
        "gh -R o/r pr view",
        "gh issue create",
        "env git status",
        // Runs no hook.
        "git push --no-verify",
    ] {
        assert!(!asks_to_push(no), "{no}");
    }
}

#[cfg(unix)]
#[test]
fn the_pre_push_hook_git_would_run_is_named_and_never_run() {
    use std::os::unix::fs::PermissionsExt as _;
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "--quiet"]);
    let ran = repo.path().join("ran");
    let write = |path: &str, mode: u32| {
        let path = repo.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    git(&["config", "core.hooksPath", ".git/hooks"]);
    assert_eq!(pre_push_hook(repo.path()).unwrap(), None);
    write(".git/hooks/pre-push", 0o644);
    assert_eq!(pre_push_hook(repo.path()).unwrap(), None);
    write(".git/hooks/pre-push", 0o755);
    assert_eq!(
        pre_push_hook(repo.path()).unwrap().as_deref(),
        Some(".git/hooks/pre-push")
    );
    git(&["config", "core.hooksPath", ".husky"]);
    assert_eq!(pre_push_hook(repo.path()).unwrap(), None);
    write(".husky/pre-push", 0o755);
    std::fs::create_dir(repo.path().join("sub")).unwrap();
    assert_eq!(
        pre_push_hook(&repo.path().join("sub")).unwrap().as_deref(),
        Some(".husky/pre-push")
    );
    // A name from the repository cannot reorder the card or fill it.
    let odd = format!("{}\u{202e}", "h".repeat(200));
    git(&["config", "core.hooksPath", &odd]);
    write(&format!("{odd}/pre-push"), 0o755);
    let shown = pre_push_hook(repo.path()).unwrap().unwrap();
    assert_eq!(shown.chars().count(), 120);
    assert!(shown.ends_with("\u{fffd}/pre-push") && shown.starts_with('…'));
    assert!(!ran.exists());
}
