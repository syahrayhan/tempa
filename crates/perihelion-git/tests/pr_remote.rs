//! The reads and changes end to end, against fake `gh` and `glab` programs: no request leaves
//! the machine. `PATH` is shared by a whole process, so the test starts itself again with the
//! fakes first on it.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use perihelion_git::{
    DraftComment, Error, IssueState, MergeMethod, Posted, PrAction, PrCheck, PrHost, ReviewOutcome,
    ReviewSubmission, Verdict, branch_pr_in, create_pr_in, current_pr, failed_check_logs,
    list_issues_in, pr_activity, pr_comment, pr_detail, pr_diff, reply_to_thread, run_pr_change,
    submit_review,
};

const CHILD: &str = "PERIHELION_FAKE_CLI";

/// Logs each call (arguments, then stdin) to `calls` and answers from `answers`.
const FAKE: &str = r#"#!/bin/sh
dir="$PERIHELION_FAKE_CLI"
{ printf '%s' "$(basename "$0")"; printf ' [%s]' "$@"; printf ' <%s>\n' "$(cat)"; } >> "$dir/calls"
[ -z "$GH_REPO$GH_HOST$GITLAB_HOST$GL_HOST$GITLAB_REPO" ] || touch "$dir/redirected"
case "$*" in
  "repo view --json url") echo '{"url":"https://github.com/o/r"}' ;;
  "repo view -F json") echo '{"web_url":"https://gitlab.com/g/sub/r"}' ;;
  "mr view"*) cat "$dir/gl_mr.json" ;;
  "mr create"*) echo 'https://gitlab.com/g/sub/r/-/merge_requests/8' ;;
  "pr view 404 "*) echo "GraphQL: Could not resolve to a PullRequest with the number of 404." >&2; exit 1 ;;
  "pr view 5 -R "*) cat "$dir/live.json" ;;
  "run view"*) head -c 34000000 /dev/zero | tr '\0' 'x'; printf '\nthe end of the log\n' ;;
  "pr view"*) cat "$dir/gh_view.json" ;;
  *"/artifacts?per_page"*) printf 'HTTP/2.0 200 OK\r\n\r\n[{"number":1,"name":"report","type":"embedded_html","body":"<p>ok</p>"}]' ;;
  *"actions/runs?head_sha"*) cat "$dir/runs.json" ;;
  *"/pulls?state=open&head="*) cat "$dir/heads.json" ;;
  *"--method POST"*) ;;
  "pr diff 6 "*) echo 'HTTP 406: Sorry, the diff exceeded the maximum number of lines (20000) too_large' >&2; exit 1 ;;
  *"pulls/6/files?per_page=100") printf '[{"filename":"a","status":"modified","patch":"@@ -1 +1 @@\\n-a\\n+b"}][{"filename":"z","status":"added","additions":30000,"changes":30000}]' ;;
  "pr diff"*) printf 'diff --git a/a b/a\n@@ -1,2 +1,2 @@\n-a\n+b\n \n' ;;
  "mr approve"*) ;;
  "mr close"*) echo 'PUT https://gitlab.com/api/v4/x: 502 {message: Bad Gateway}' >&2; exit 1 ;;
  "mr reopen"*) echo 'PUT https://gitlab.com/api/v4/x: 403 {message: 403 Forbidden}' >&2; exit 1 ;;
  *"/discussions --input"*) if [ -f "$dir/once" ]; then echo 'glab: refused (HTTP 422)' >&2; exit 1; fi; touch "$dir/once" ;;
  *"graphql"*"reviewThreads"*) cat "$dir/activity.json" ;;
  *"graphql"*"node(id"*) cat "$dir/thread.json" ;;
  *"graphql"*"defaultBranchRef"*) cat "$dir/deletable.json" ;;
  *"graphql"*"mutation"*) echo '{}' ;;
  *"graphql"*) cat "$dir/gh_repo.json" ;;
  *"discussions?"*) echo '[]' ;;
  *"/commits?"*) cat "$dir/gl_commits.json" ;;
  *"/approvals") cat "$dir/gl_approvals.json" ;;
  *"/jobs?"*) cat "$dir/gl_jobs.json" ;;
  "api"*"merge_requests/5") cat "$dir/gl_mr.json" ;;
  "api projects/g%2Fsub%2Fr/merge_requests/5?"*) cat "$dir/gl_mr.json" ;;
  "api"*" user") echo '{"username":"me"}' ;;
  "api"*" projects/g%2Fsub%2Fr") cat "$dir/gl_project.json" ;;
esac
"#;

#[test]
fn reads_and_changes_go_to_the_right_commands() {
    if let Ok(dir) = std::env::var(CHILD) {
        return drive(Path::new(&dir));
    }
    if !perihelion_git::is_git_available() {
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
    for (name, answer) in [
        ("activity.json", ACTIVITY),
        ("deletable.json", DELETABLE),
        ("thread.json", THREAD),
        ("live.json", &live("OPEN", 'a')),
    ] {
        std::fs::write(tmp.path().join(name), answer).unwrap();
    }
    let path = format!(
        "{}:{}",
        tmp.path().display(),
        std::env::var("PATH").unwrap()
    );
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "reads_and_changes_go_to_the_right_commands"])
        .env("PATH", path)
        .env(CHILD, tmp.path())
        // What would send a call elsewhere never reaches the programs.
        .envs(
            [
                "GH_REPO",
                "GH_HOST",
                "GITLAB_HOST",
                "GL_HOST",
                "GITLAB_REPO",
            ]
            .map(|name| (name, "up/r")),
        )
        .status()
        .unwrap();
    assert!(status.success());
    assert!(!tmp.path().join("redirected").exists());
}

const ACTIVITY: &str = r#"{"data":{"repository":{"pullRequest":{
  "reviewThreads":{"pageInfo":{"hasNextPage":false},"nodes":[
    {"id":"PRRT_1","isResolved":false,"isOutdated":false,"path":"src/a.rs","line":7,
     "diffSide":"RIGHT","comments":{"pageInfo":{"hasNextPage":false},"nodes":[
      {"id":"C1","body":"rename this","createdAt":"2026-12-18T00:00:00Z","url":"u1",
       "authorAssociation":"MEMBER","author":{"__typename":"User","login":"bob"}}]}}]},
  "reviews":{"pageInfo":{"hasPreviousPage":false},"nodes":[
    {"id":"R1","state":"CHANGES_REQUESTED","body":"not yet","submittedAt":"2026-12-18T00:00:00Z",
     "url":"u2","authorAssociation":"MEMBER","commit":{"oid":"abc"},
     "author":{"__typename":"User","login":"bob"}}]},
  "comments":{"pageInfo":{"hasPreviousPage":false},"nodes":[
    {"id":"I1","body":"thanks","createdAt":"2026-12-18T00:00:00Z","url":"u3","isMinimized":false,
     "authorAssociation":"NONE","author":{"__typename":"User","login":"eve"}}]}
}}}}"#;

const DELETABLE: &str = r#"{"data":{"repository":{"id":"R_1","defaultBranchRef":{"name":"main"},
  "onBase":{"totalCount":0},"pullRequest":{"state":"MERGED","isCrossRepository":false,
  "headRefName":"feat/x","headRefOid":"aaaaaaa",
  "headRef":{"target":{"oid":"aaaaaaa"},"associatedPullRequests":{"totalCount":0}}}}}}"#;

const THREAD: &str =
    r#"{"data":{"node":{"pullRequest":{"number":5,"repository":{"nameWithOwner":"O/r"}}}}}"#;

/// What the host says about #5 right before a change.
fn live(state: &str, head: char) -> String {
    let head = head.to_string().repeat(40);
    format!(
        r#"{{"id":"PR_5","state":"{state}","headRefOid":"{head}","headRefName":"feat/x","headRepositoryOwner":{{"login":"fork"}},"isCrossRepository":true}}"#
    )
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
    // The page's repository is asked for, then named.
    assert!(log.starts_with("gh [repo] [view]"), "{log}");
    assert!(log.contains("gh [pr] [view] [5] [--json]"), "{log}");
    assert!(log.contains("[-R] [github.com/o/r]"), "{log}");
    assert!(log.contains("[-f] [owner=o] [-f] [repo=r]"), "{log}");
    assert!(matches!(
        pr_detail(&t.root, 404),
        Err(Error::PrNotFound(404))
    ));
    calls(fake);

    let activity = pr_activity(&t.root, &detail.repository, 5).unwrap();
    assert!(calls(fake).contains("[-F] [number=5]"));
    let thread = &activity.threads[0];
    assert_eq!(
        (thread.id.as_str(), thread.path.as_str(), thread.line),
        ("PRRT_1", "src/a.rs", Some(7))
    );
    assert_eq!(thread.notes[0].body, "rename this");
    assert_eq!(activity.comments[0].author, "eve");
    assert_eq!(activity.reviews[0].note.body, "not yet");
    assert_eq!(
        activity.reviews[0].outcome,
        Some(ReviewOutcome::ChangesRequested)
    );
    assert!(!activity.truncated);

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

    let change = |action: &PrAction| run_pr_change(&t.root, &detail.repository, 5, action);
    let set = |name: &str, answer: &str| std::fs::write(fake.join(name), answer).unwrap();
    // A fork's waiting runs are approved only for the head that was read.
    let sha = "a".repeat(40);
    set(
        "runs.json",
        r#"{"workflow_runs":[{"id":11,"pull_requests":[]}]}"#,
    );
    set(
        "heads.json",
        &format!(r#"[{{"number":5,"head":{{"sha":"{sha}"}}}}]"#),
    );
    let approve = PrAction::ApproveWorkflows { head: sha };
    change(&approve).unwrap();
    let log = calls(fake);
    assert!(
        log.contains("[--method] [POST] [repos/o/r/actions/runs/11/approve]"),
        "{log}"
    );
    set("live.json", &live("OPEN", 'd'));
    assert!(change(&approve).is_err());
    assert!(!calls(fake).contains("approve]"));
    set("live.json", &live("OPEN", 'a'));
    let merge = PrAction::Merge {
        method: MergeMethod::Squash,
        head: head.clone(),
    };
    let approve = PrAction::Approve { head: head.clone() };
    let auto = PrAction::EnableAutoMerge {
        method: MergeMethod::Squash,
        head: head.clone(),
    };

    // The id is read, then only the mutation that cannot merge at once is sent.
    change(&auto).unwrap();
    let log = calls(fake);
    assert!(log.contains("enablePullRequestAutoMerge"), "{log}");
    assert!(
        log.contains(&format!("[-f] [id=PR_5] [-f] [head={head}]")),
        "{log}"
    );
    assert!(!log.contains("[merge]"), "{log}");

    change(&merge).unwrap();
    assert!(calls(fake).contains("[--match-head-commit]"));
    change(&approve).unwrap();
    assert!(calls(fake).contains("[repos/o/r/pulls/5/reviews]"));

    set("live.json", &live("OPEN", 'd'));
    let moved = change(&approve).unwrap_err().to_string();
    assert!(moved.contains("new commits"), "{moved}");
    assert!(!calls(fake).contains("reviews]"));

    set("live.json", &live("MERGED", 'd'));
    let merged = change(&merge).unwrap_err().to_string();
    assert!(merged.contains("already merged"), "{merged}");
    assert!(!calls(fake).contains("[merge]"));

    let resolve = PrAction::ResolveThread {
        id: "PRRT_1".to_string(),
        resolved: true,
    };
    change(&resolve).unwrap();
    assert!(calls(fake).contains("resolveReviewThread"));
    for other in [
        r#"{"data":{"node":{"pullRequest":{"number":6,"repository":{"nameWithOwner":"o/r"}}}}}"#,
        r#"{"data":{"node":{"pullRequest":{"number":5,"repository":{"nameWithOwner":"o/s"}}}}}"#,
        r#"{"data":{"node":{}}}"#,
    ] {
        set("thread.json", other);
        assert!(change(&resolve).is_err(), "{other}");
        assert!(!calls(fake).contains("mutation"), "{other}");
    }

    calls(fake);
    change(&PrAction::EditComment {
        id: "IC_1".to_string(),
        line: false,
        body: "@not-a-file".to_string(),
    })
    .unwrap();
    change(&PrAction::React {
        subject: "PR_5".to_string(),
        content: perihelion_git::Reaction::Rocket,
        on: true,
    })
    .unwrap();
    let log = calls(fake);
    assert!(log.contains("updateIssueComment"), "{log}");
    assert!(log.contains("[-f] [body=@not-a-file]"), "{log}");
    assert!(log.contains("addReaction"), "{log}");

    calls(fake);
    let read = perihelion_git::pr_artifacts(&t.root, &detail.repository, 5, &head, 2).unwrap();
    assert_eq!(read.items.len(), 1);
    let log = calls(fake);
    let asked = format!("[repos/o/r/pulls/5/artifacts?per_page=5&page=2&commit_oid={head}]");
    assert!(log.contains(&asked), "{log}");

    // A log past the output limit keeps its end.
    let failed = PrCheck {
        name: "build".into(),
        state: "FAILURE".into(),
        link: Some("https://github.com/o/r/actions/runs/1/job/2".into()),
    };
    let logs = failed_check_logs(&t.root, None, &[failed], 1000);
    assert!(logs.ends_with("the end of the log"), "{logs}");
    calls(fake);

    let delete = |branch: &str| {
        run_pr_change(
            &t.root,
            &detail.repository,
            5,
            &PrAction::DeleteBranch(branch.to_string()),
        )
    };
    assert!(delete("other").is_err());
    assert!(!calls(fake).contains("updateRefs"));
    delete("feat/x").unwrap();
    let log = calls(fake);
    assert!(log.contains("updateRefs"), "{log}");
    assert!(
        log.contains("[-f] [repo=R_1] [-f] [ref=refs/heads/feat/x] [-f] [head=aaaaaaa]"),
        "{log}"
    );
    set("deletable.json", &DELETABLE.replace("false", "true"));
    assert!(delete("feat/x").is_err());
    assert!(!calls(fake).contains("updateRefs"));

    // A diff keeps its last context line, and says which commit it is of.
    set("live.json", &live("OPEN", 'a'));
    let diff = pr_diff(&t.root, &detail.repository, 5, None).unwrap();
    assert!(diff.patch.ends_with("+b\n \n"), "{:?}", diff.patch);
    assert_eq!(diff.head, "a".repeat(40));
    assert!(calls(fake).contains("[pr] [diff] [5] [-R] [github.com/o/r]"));

    reply_to_thread(&t.root, &detail.repository, 5, "PRRT_1", "ok").unwrap_err();
    set("thread.json", THREAD);
    reply_to_thread(&t.root, &detail.repository, 5, "PRRT_1", "ok").unwrap();
    assert!(calls(fake).contains("addPullRequestReviewThreadReply"));

    let draft = |id| DraftComment {
        id,
        path: "src/a.rs".into(),
        line: 3,
        body: "no".into(),
        ..DraftComment::default()
    };
    let mut review = ReviewSubmission {
        verdict: Verdict::Approve,
        body: "fine".into(),
        comments: vec![draft(1), draft(2)],
        head: "a".repeat(40),
    };
    let sent = submit_review(&t.root, &detail.repository, 5, &review, &mut |_| {}).unwrap();
    assert_eq!((sent.posted.len(), sent.error), (2, None));
    assert!(calls(fake).contains("[repos/o/r/pulls/5/reviews]"));
    // An approval of a commit that is no longer the head is not sent.
    set("live.json", &live("OPEN", 'd'));
    let sent = submit_review(&t.root, &detail.repository, 5, &review, &mut |_| {}).unwrap();
    assert!(sent.posted.is_empty());
    assert!(sent.error.unwrap().message.contains("new commits"));
    assert!(!calls(fake).contains("reviews]"));

    // Too big to diff as a whole: the files are read page by page.
    calls(fake);
    let diff = pr_diff(&t.root, &detail.repository, 6, None).unwrap();
    assert!(diff.patch.contains("+b\n") && diff.patch.contains("b/z"));
    assert_eq!((diff.omitted.len(), diff.omitted[0].additions), (1, 30000));
    assert!(!diff.partial);
    assert!(calls(fake).contains("[--paginate] [repos/o/r/pulls/6/files?per_page=100]"));

    // The list and branch reads now ask for the head commit the merge button pins.
    assert_eq!(current_pr(&t.root).unwrap().unwrap().head_sha, head);
    assert!(calls(fake).contains("headRefOid,mergedAt,closedAt]"));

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

    // GitLab posts one comment at a time: what did not get through is not claimed.
    review.head = detail.info.head_sha.clone();
    let mut heard = Vec::new();
    let sent = submit_review(&t.root, &detail.repository, 5, &review, &mut |part| {
        heard.push(part)
    })
    .unwrap();
    assert_eq!(sent.posted, [1]);
    // Said as it landed, not only at the end.
    assert_eq!(heard, [Posted::Comment(1)]);
    assert!(!sent.body_posted);
    let error = sent.error.unwrap();
    assert!(
        error.message.contains("refused") && !error.unsure,
        "{error:?}"
    );
    let log = calls(fake);
    assert!(
        !log.contains("/notes]") && !log.contains("[approve]"),
        "{log}"
    );
    pr_comment(&t.root, 5, "-x").unwrap();
    assert_eq!(
        calls(fake),
        "glab [api] [-X] [POST] [projects/:id/merge_requests/5/notes] [--input] [-] [-H] \
         [Content-Type: application/json] <{\"body\":\"-x\"}>\n"
    );

    // A server error may come after the change was made; a 403 says it was not.
    for (action, unsure) in [(PrAction::Close, true), (PrAction::Reopen, false)] {
        let error = run_pr_change(&t.root, &detail.repository, 5, &action).unwrap_err();
        assert_eq!(error.unsure(), unsure, "{error}");
    }

    // What an agent's tools call names the repository, on GitLab too.
    t.git(&["checkout", "-q", "-b", "feat/y"]);
    let repo = detail.repository.clone();
    calls(fake);
    assert_eq!(branch_pr_in(&t.root, &repo).unwrap().unwrap().number, 5);
    let made = create_pr_in(&t.root, &repo, "feat/y", None, "t", "b", false).unwrap();
    assert!(made.ends_with("/8"), "{made}");
    let plain = perihelion_git::IssueFilter::default();
    list_issues_in(&t.root, &repo, IssueState::Open, "", &plain, 5).unwrap();
    let log = calls(fake);
    for call in [
        "[view] [-F] [json] [feat/y] [-R] [https://gitlab.com/g/sub/r]",
        "[-R] [https://gitlab.com/g/sub/r] [--source-branch=feat/y]",
        "[projects/g%2Fsub%2Fr/issues?per_page=5&state=opened&order_by=updated_at&sort=desc] [--hostname] [gitlab.com]",
    ] {
        assert!(log.contains(call), "{call}: {log}");
    }
}
