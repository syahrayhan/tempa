//! The reads and changes end to end, against fake `gh` and `glab` programs: no request leaves
//! the machine. `PATH` is shared by a whole process, so the test starts itself again with the
//! fakes first on it.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use tempa_git::{
    Error, PrAction, PrHost, current_pr, pr_activity, pr_comment, pr_detail, run_pr_change,
};

const CHILD: &str = "TEMPA_FAKE_CLI";

/// Logs each call (arguments, then stdin) to `calls` and answers from `answers`.
const FAKE: &str = r#"#!/bin/sh
dir="$TEMPA_FAKE_CLI"
{ printf '%s' "$(basename "$0")"; printf ' [%s]' "$@"; printf ' <%s>\n' "$(cat)"; } >> "$dir/calls"
case "$*" in
  "pr view 404 "*) echo "GraphQL: Could not resolve to a PullRequest with the number of 404." >&2; exit 1 ;;
  "pr view 5 -R "*) cat "$dir/deletable.json" ;;
  "pr view"*) cat "$dir/gh_view.json" ;;
  *"graphql"*"reviewThreads"*) echo '{"data":{"repository":{"pullRequest":{}}}}' ;;
  *"graphql"*) cat "$dir/gh_repo.json" ;;
  *"discussions?"*) echo '[]' ;;
  *"/commits?"*) cat "$dir/gl_commits.json" ;;
  *"/approvals") cat "$dir/gl_approvals.json" ;;
  *"/jobs?"*) cat "$dir/gl_jobs.json" ;;
  "api"*"merge_requests/5") cat "$dir/gl_mr.json" ;;
  "api projects/:id/merge_requests/5?"*) cat "$dir/gl_mr.json" ;;
  "api"*" user") echo '{"username":"me"}' ;;
  "api"*" projects/g%2Fsub%2Fr") cat "$dir/gl_project.json" ;;
esac
"#;

#[test]
fn reads_and_changes_go_to_the_right_commands() {
    if let Ok(dir) = std::env::var(CHILD) {
        return drive(Path::new(&dir));
    }
    if !tempa_git::is_git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    for program in ["gh", "glab"] {
        let path = tmp.path().join(program);
        std::fs::write(&path, FAKE).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    for entry in std::fs::read_dir(fixtures).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), tmp.path().join(entry.file_name())).unwrap();
    }
    std::fs::write(
        tmp.path().join("deletable.json"),
        r#"{"headRefName":"feat/x","isCrossRepository":false,"state":"MERGED"}"#,
    )
    .unwrap();
    let path = format!(
        "{}:{}",
        tmp.path().display(),
        std::env::var("PATH").unwrap()
    );
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "reads_and_changes_go_to_the_right_commands"])
        .env("PATH", path)
        .env(CHILD, tmp.path())
        .status()
        .unwrap();
    assert!(status.success());
}

/// The calls made since the last look.
fn calls(dir: &Path) -> String {
    let log = dir.join("calls");
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(log);
    text
}

fn drive(fake: &Path) {
    let t = repo!(committed);
    t.git(&["remote", "add", "origin", "https://github.com/o/r.git"]);

    let detail = pr_detail(&t.root, 5).unwrap();
    assert_eq!((detail.info.number, detail.viewer.as_str()), (5, "me"));
    let head = detail.info.head_sha.clone();
    let log = calls(fake);
    assert!(log.starts_with("gh [pr] [view] [5] [--json]"), "{log}");
    assert!(log.contains("[-f] [owner=o] [-f] [repo=r]"), "{log}");
    assert!(matches!(
        pr_detail(&t.root, 404),
        Err(Error::PrNotFound(404))
    ));
    calls(fake);

    pr_activity(&t.root, &detail.repository, 5).unwrap();
    assert!(calls(fake).contains("[-F] [number=5]"));

    // Text goes over stdin, not through a shell and not in the argument list.
    let body = "--admin $(touch pwned) `x`";
    let comment = PrAction::Comment(body.to_string());
    run_pr_change(&t.root, &detail.repository, 5, &comment).unwrap();
    assert_eq!(
        calls(fake),
        format!("gh [pr] [comment] [5] [-R] [github.com/o/r] [--body-file] [-] <{body}>\n")
    );
    pr_comment(&t.root, 5, body).unwrap();
    assert_eq!(
        calls(fake),
        format!("gh [pr] [comment] [5] [--body-file] [-] <{body}>\n")
    );
    assert!(!t.exists("pwned"));

    let delete = |branch: &str| {
        run_pr_change(
            &t.root,
            &detail.repository,
            5,
            &PrAction::DeleteBranch(branch.to_string()),
        )
    };
    assert!(delete("other").is_err());
    assert!(!calls(fake).contains("DELETE"));
    delete("feat/x").unwrap();
    assert!(calls(fake).contains("[DELETE] [repos/o/r/git/refs/heads/feat/x]"));
    std::fs::write(
        fake.join("deletable.json"),
        r#"{"headRefName":"feat/x","isCrossRepository":true,"state":"MERGED"}"#,
    )
    .unwrap();
    assert!(delete("feat/x").is_err());
    assert!(!calls(fake).contains("DELETE"));

    // The list and branch reads now ask for the head commit the merge button pins.
    assert_eq!(current_pr(&t.root).unwrap().unwrap().head_sha, head);
    assert!(calls(fake).contains("headRefOid]"));

    t.git(&[
        "remote",
        "set-url",
        "origin",
        "https://gitlab.com/g/sub/r.git",
    ]);
    let detail = pr_detail(&t.root, 5).unwrap();
    assert_eq!(detail.repository.host, PrHost::GitLab);
    assert_eq!(detail.checks.len(), 3);
    let log = calls(fake);
    assert!(
        log.contains("[projects/1/pipelines/9/jobs?per_page=100]"),
        "{log}"
    );
    pr_activity(&t.root, &detail.repository, 5).unwrap();
    assert!(calls(fake).contains("discussions?per_page=100&page=1"));
    pr_comment(&t.root, 5, "-x").unwrap();
    assert_eq!(
        calls(fake),
        "glab [api] [-X] [POST] [projects/:id/merge_requests/5/notes] [--input] [-] [-H] \
         [Content-Type: application/json] <{\"body\":\"-x\"}>\n"
    );
}
