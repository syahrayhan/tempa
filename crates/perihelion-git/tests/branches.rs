mod common;

use perihelion_git::{
    BranchInfo, Error, checkout_branch, comparison_refs, create_branch, fetch_origin, list_branches,
};

fn find<'a>(all: &'a [BranchInfo], name: &str) -> &'a BranchInfo {
    all.iter()
        .find(|b| b.name == name)
        .unwrap_or_else(|| panic!("no branch {name}: {all:?}"))
}

#[test]
fn create_checkout_and_list() {
    let t = repo!(committed);
    create_branch(&t.root, "feature/a", None).unwrap();
    assert_eq!(t.git(&["branch", "--show-current"]), "feature/a");
    checkout_branch(&t.root, "main").unwrap();
    assert_eq!(t.git(&["branch", "--show-current"]), "main");

    let all = list_branches(&t.root).unwrap();
    assert_eq!(all.len(), 2);
    let main = find(&all, "main");
    assert!(main.is_current && !main.is_remote);
    assert_eq!(
        (main.upstream.clone(), main.ahead, main.behind),
        (None, 0, 0)
    );
    assert!(!find(&all, "feature/a").is_current);
}

#[test]
fn comparison_refs_name_local_and_remote_branches() {
    let t = repo!(committed);
    let head = t.git(&["rev-parse", "HEAD"]);
    t.git(&["update-ref", "refs/remotes/origin/main", &head]);
    t.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
    ]);
    let mut refs = comparison_refs(&t.root).unwrap();
    refs.sort();
    assert_eq!(refs, ["main", "origin/main"]);
}

#[test]
fn create_with_start_point_and_invalid_names() {
    let t = repo!(committed);
    let first = t.git(&["rev-parse", "HEAD"]);
    t.write("b.txt", "b\n");
    t.commit_all("second");
    create_branch(&t.root, "old", Some(&first)).unwrap();
    assert_eq!(t.git(&["rev-parse", "HEAD"]), first);

    for bad in ["", "  ", "-x", "a b", "a..b", "x.lock", "~x"] {
        assert!(
            matches!(
                create_branch(&t.root, bad, None),
                Err(Error::InvalidInput(_))
            ),
            "{bad:?}"
        );
    }
    assert!(matches!(
        create_branch(&t.root, "ok", Some("--orphan")),
        Err(Error::InvalidInput(_))
    ));
    assert!(create_branch(&t.root, "old", None).is_err(), "duplicate");
    assert!(matches!(
        checkout_branch(&t.root, ""),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        checkout_branch(&t.root, "-b"),
        Err(Error::InvalidInput(_))
    ));
    assert!(checkout_branch(&t.root, "missing").is_err());
}

#[test]
fn remote_branches_ahead_behind_and_dedup() {
    let t = repo!(committed);
    let bare = tempfile::tempdir().unwrap();
    let bare_path = bare.path().canonicalize().unwrap();
    common::run_git(&bare_path, &["init", "-q", "--bare", "-b", "main"]);
    t.git(&["remote", "add", "origin", bare_path.to_str().unwrap()]);
    t.git(&["push", "-q", "-u", "origin", "main"]);
    t.git(&["branch", "remote-only"]);
    t.git(&["push", "-q", "origin", "remote-only"]);
    t.git(&["branch", "-D", "remote-only"]);

    t.write("x.txt", "x\n");
    t.commit_all("local ahead");
    let all = list_branches(&t.root).unwrap();
    let main = find(&all, "main");
    assert_eq!(main.upstream.as_deref(), Some("origin/main"));
    assert_eq!((main.ahead, main.behind), (1, 0));
    // origin/main is deduplicated against local main; origin/HEAD never shows.
    assert!(
        all.iter()
            .all(|b| b.name != "origin/main" && b.name != "origin/HEAD")
    );
    let remote = find(&all, "origin/remote-only");
    assert!(remote.is_remote && !remote.is_current);

    // Another clone pushes; fetch makes us behind.
    let other = tempfile::tempdir().unwrap();
    let other_path = other.path().canonicalize().unwrap().join("c");
    common::run_git(
        other.path(),
        &[
            "clone",
            "-q",
            bare_path.to_str().unwrap(),
            other_path.to_str().unwrap(),
        ],
    );
    common::run_git(&other_path, &["config", "user.email", "o@example.com"]);
    common::run_git(&other_path, &["config", "user.name", "O"]);
    std::fs::write(other_path.join("o.txt"), "o\n").unwrap();
    common::run_git(&other_path, &["add", "-A"]);
    common::run_git(&other_path, &["commit", "-q", "-m", "other"]);
    common::run_git(&other_path, &["push", "-q", "origin", "main"]);
    fetch_origin(&t.root).unwrap();
    let main = find(&list_branches(&t.root).unwrap(), "main").clone();
    assert_eq!((main.ahead, main.behind), (1, 1));

    // Checking out a remote-only branch creates a tracking branch, by either spelling.
    checkout_branch(&t.root, "origin/remote-only").unwrap();
    assert_eq!(t.git(&["branch", "--show-current"]), "remote-only");
    assert_eq!(
        find(&list_branches(&t.root).unwrap(), "remote-only")
            .upstream
            .as_deref(),
        Some("origin/remote-only")
    );
    checkout_branch(&t.root, "main").unwrap();
    checkout_branch(&t.root, "origin/remote-only").unwrap(); // reuses the local branch
    assert_eq!(t.git(&["branch", "--show-current"]), "remote-only");
}

#[test]
fn fetch_prunes_deleted_remote_branches() {
    let t = repo!(committed);
    let bare = tempfile::tempdir().unwrap();
    let bare_path = bare.path().canonicalize().unwrap();
    common::run_git(&bare_path, &["init", "-q", "--bare", "-b", "main"]);
    t.git(&["remote", "add", "origin", bare_path.to_str().unwrap()]);
    t.git(&["push", "-q", "origin", "main:gone"]);
    fetch_origin(&t.root).unwrap();
    assert!(
        list_branches(&t.root)
            .unwrap()
            .iter()
            .any(|b| b.name == "origin/gone")
    );
    common::run_git(&bare_path, &["branch", "-D", "gone"]);
    fetch_origin(&t.root).unwrap();
    assert!(
        list_branches(&t.root)
            .unwrap()
            .iter()
            .all(|b| b.name != "origin/gone")
    );
}
