use std::path::Path;
use std::sync::{Arc, Mutex};

use super::*;
use crate::fake_server::{Got, in_child, serve};
use crate::forge::{HostTokens, SourceHosts};

/// The `src` program: it keeps what it was asked and hands out a token.
const SRC: &str = "echo \"$@ [$SRC_TOKEN]\" >> \"$HOME/src.args\"; echo src-secret";

fn hosts(at: &str, off: bool) {
    crate::set_source_hosts(Some(SourceHosts {
        off: if off {
            vec![PrHost::TanStackSource]
        } else {
            vec![]
        },
        tokens: HostTokens {
            read: None,
            apis: vec![(PrHost::TanStackSource, format!("http://{at}"))],
        },
        ..Default::default()
    }));
}

fn repo() -> RepoId {
    crate::repo_of_remote("https://source.tanstack.com/@ana/harbor.git").unwrap()
}

const PULL: &str = r#"{"number":7,"title":"Sync","state":"open","draft":false,"author":"bo",
    "labels":["bug"],"head":"refs/heads/sync","base":"main","createdAt":1765000000000,
    "body":"Body","headRepo":null,"headSha":"abc","mergeable":true,"changedFiles":2,
    "reviewRequests":["cy"],"autoMerge":null,"mergedAt":null}"#;

fn answer(line: &str) -> (u16, String, String) {
    let body = match line.split_once(' ').unwrap() {
        ("GET", "/user") => r#"{"username":"ana"}"#.to_owned(),
        ("GET", "/repos/ana/harbor") => {
            r#"{"owner":"ana","name":"harbor","defaultBranch":"main","visibility":"private"}"#
                .to_owned()
        }
        ("GET", "/repos/ana/harbor/pulls/7") => PULL.to_owned(),
        ("GET", "/repos/ana/harbor/pulls?state=open") => {
            format!(r#"{{"items":[{PULL}],"next":null}}"#)
        }
        ("GET", "/repos/ana/harbor/check-runs?sha=abc") => r#"[
            {"jobId":"j1","name":"unit","status":"completed","conclusion":"success","startedAt":1},
            {"jobId":"j2","name":"unit","status":"completed","conclusion":"failure","startedAt":2},
            {"name":"old","view":"superseded","status":"completed","conclusion":"failure"},
            {"name":"lint","status":"queued"}]"#
            .to_owned(),
        ("GET", "/repos/ana/harbor/ci/runs?pull=7&limit=30") => {
            r#"{"items":[{"id":"ab-1","workflow":"CI","headSha":"abc"}],"next":null}"#.to_owned()
        }
        ("GET", "/repos/ana/harbor/ci/runs/ab-1") => {
            r#"{"id":"ab-1","jobs":[{"key":"test (linux)","name":"unit","jobId":"j2"}]}"#.to_owned()
        }
        ("GET", "/repos/ana/harbor/pulls/7/checks") => {
            r#"{"checks":[{"name":"deploy","state":"pending"}],"mayMerge":true,"upToDate":false}"#
                .to_owned()
        }
        ("GET", "/repos/ana/harbor/pulls/7/files") => {
            r#"{"files":[{"path":"a.txt","status":"modified","additions":1,"deletions":1},
                {"path":"big","status":"added","additions":900,"deletions":0}]}"#
                .to_owned()
        }
        ("GET", "/repos/ana/harbor/pulls/7/commits") => {
            r#"{"available":true,"commits":[{"sha":"abc","title":"Sync",
                "author":{"name":"Bo","timestamp":1765000000}}]}"#
                .to_owned()
        }
        ("GET", "/repos/ana/harbor/issues/7") => r#"{"number":7,"kind":"pull","timeline":[
            {"id":1,"comment":"looks good","author":"cy","at":1765000000000,"review":"approved"},
            {"id":2,"comment":"hi","author":"bo","at":1765000000000},
            {"id":3,"comment":"spam","author":"x","at":1765000000000,"moderation":"hidden"},
            {"event":"labeled"}],"next":null}"#
            .to_owned(),
        ("GET", "/repos/ana/harbor/pulls/7/comments") => r#"[{"id":9,"path":"a.txt",
            "side":"old","line":1,"outdated":false,"resolved":false,
            "comments":[{"id":4,"comment":"why","author":"cy","at":1765000000000}]}]"#
            .to_owned(),
        ("GET", "/repos/ana/harbor/pulls/7/diff") => r#"{"available":true,"truncated":true,
            "headSha":"abc","patch":"diff --git a/a.txt b/a.txt\n@@ -1 +1 @@\n-old\n+new\n"}"#
            .to_owned(),
        ("GET", "/repos/ana/harbor/ci/runs/ab-1/jobs/test%20%28linux%29/logs?from=1&to=1") => {
            let steps = "x-log-steps: [{\"lines\":2},{\"lines\":1}]\r\n";
            return (200, steps.to_owned(), "first\n".to_owned());
        }
        ("GET", "/repos/ana/harbor/ci/runs/ab-1/jobs/test%20%28linux%29/logs?from=1&to=3") => {
            return (200, String::new(), "first\nthen\nboom\n".to_owned());
        }
        ("PUT", "/repos/ana/harbor/pulls/7/merge") => "{}".to_owned(),
        ("POST", "/repos/ana/harbor/issues/7/labels") => "{}".to_owned(),
        ("POST", "/repos/ana/harbor/pulls/7/reviews") => return (0, String::new(), String::new()),
        ("GET", "/repos/ana/harbor/issues?state=open&assignee=%40me") => r#"{"items":[
            {"number":2,"title":"Broken","state":"open","author":"bo","labels":["bug"],
             "assignees":[{"username":"ana"}],"comments":1,"createdAt":1765000000000}],
            "next":null}"#
            .to_owned(),
        ("POST", "/repos/ana/harbor/issues") => r#"{"number":3}"#.to_owned(),
        ("PUT", "/repos/ana/harbor/issues/3/labels") => {
            return (403, String::new(), r#"{"message":"not yours"}"#.to_owned());
        }
        ("POST", "/repos") => r#"{"owner":"ana","name":"harbor"}"#.to_owned(),
        _ => return (404, String::new(), r#"{"message":"not found"}"#.to_owned()),
    };
    (200, String::new(), body)
}

fn writes(got: &Arc<Mutex<Vec<Got>>>) -> Vec<String> {
    got.lock()
        .unwrap()
        .iter()
        .filter(|g| !g.line.starts_with("GET "))
        .map(|g| format!("{} {}", g.line, g.body))
        .collect()
}

#[test]
fn a_pull_request_is_read_and_merged_with_the_programs_token() {
    let name = "tanstack::tests::a_pull_request_is_read_and_merged_with_the_programs_token";
    let Some(home) = in_child(name, &[("src", SRC)]) else {
        return;
    };
    let (at, got) = serve(answer);
    hosts(&at, false);
    let dir = Path::new("/");
    let repo = repo();
    assert_eq!(
        (repo.host, repo.path.as_str()),
        (PrHost::TanStackSource, "@ana/harbor")
    );

    let detail = TanStack.detail(dir, &repo, 7).unwrap();
    assert_eq!(
        detail.info.url,
        "https://source.tanstack.com/@ana/harbor/pull/7"
    );
    assert_eq!(RepoId::from_pr_url(&detail.info.url), Some(repo.clone()));
    assert_eq!(
        (detail.viewer.as_str(), detail.info.head_branch.as_str()),
        ("ana", "sync")
    );
    assert!(detail.is_private && !detail.is_fork && detail.behind_base);
    assert_eq!(
        detail.merge_methods,
        [MergeMethod::Merge, MergeMethod::Squash]
    );
    // The newer run of a check counts, a superseded one does not, and one the merge waits
    // for that has not reported is not passed.
    let checks: Vec<_> = detail
        .checks
        .iter()
        .map(|c| (c.name.as_str(), c.status))
        .collect();
    assert_eq!(
        checks,
        [
            ("unit", CheckStatus::Success),
            ("CI/unit", CheckStatus::Failure),
            ("lint", CheckStatus::Pending),
            ("deploy", CheckStatus::Pending),
        ]
    );
    let reviewers: Vec<_> = detail
        .reviewers
        .iter()
        .map(|r| (r.login.as_str(), r.outcome))
        .collect();
    assert_eq!(reviewers, [("cy", Some(ReviewOutcome::Approved))]);

    let activity = TanStack.activity(dir, &repo, 7).unwrap();
    assert_eq!(activity.comments.len(), 1, "a hidden one is left out");
    assert_eq!(activity.reviews.len(), 1);
    assert!(activity.threads[0].old_side);

    let diff = TanStack.diff(dir, &repo, 7, None).unwrap();
    assert!(diff.partial);
    assert_eq!(diff.omitted.len(), 1);
    assert_eq!(diff.omitted[0].path, "big");

    let rows = TanStack.rows(dir, &repo, "open", "", 10).unwrap();
    assert_eq!(rows[0].info.base_branch, "main");

    let failed = crate::PrCheck {
        name: "CI/unit".into(),
        state: "FAILURE".into(),
        link: Some(detail.checks[1].link.clone()),
    };
    let logs = crate::failed_check_logs(&home, Some(&repo), &[failed], 1000);
    assert_eq!(logs, "=== CI/unit (FAILURE) ===\nfirst\nthen\nboom");

    let merge = PrAction::Merge {
        method: MergeMethod::Squash,
        head: "abc".into(),
    };
    TanStack.change(dir, &repo, 7, &merge).unwrap();
    let rebase = PrAction::Merge {
        method: MergeMethod::Rebase,
        head: "abc".into(),
    };
    assert!(TanStack.change(dir, &repo, 7, &rebase).is_err());
    assert_eq!(
        writes(&got),
        ["PUT /repos/ana/harbor/pulls/7/merge {\"merge_method\":\"squash\",\"sha\":\"abc\"}"]
    );

    assert!(
        got.lock()
            .unwrap()
            .iter()
            .all(|g| g.auth == "Bearer src-secret")
    );
    let asked = std::fs::read_to_string(home.join("src.args")).unwrap();
    assert!(
        asked.starts_with("auth token --hostname source.tanstack.com []"),
        "{asked}"
    );
}

#[test]
fn a_lost_review_is_sent_once_and_a_half_made_issue_says_where_it_is() {
    let name = "tanstack::tests::a_lost_review_is_sent_once_and_a_half_made_issue_says_where_it_is";
    let Some(_) = in_child(name, &[("src", SRC)]) else {
        return;
    };
    let (at, got) = serve(answer);
    hosts(&at, false);
    let dir = Path::new("/");
    let repo = repo();

    let filter = IssueFilter {
        assignee: Some(Assignee::Me),
        ..Default::default()
    };
    let issues = TanStack
        .issues(dir, &repo, IssueState::Open, "", &filter, 20)
        .unwrap();
    assert_eq!(
        issues[0].url,
        "https://source.tanstack.com/@ana/harbor/issues/2"
    );
    assert_eq!(issues[0].facts.assignees, ["ana"]);
    // A pull request is not shown as an issue.
    assert!(TanStack.issue(dir, &repo, 7).is_err());

    let range = DraftComment {
        path: "a.txt".into(),
        line: 3,
        start_line: Some(1),
        body: "here".into(),
        ..Default::default()
    };
    let review = ReviewSubmission {
        verdict: Verdict::RequestChanges,
        body: "No".into(),
        comments: vec![range],
        head: "old".into(),
    };
    let mut result = ReviewResult::default();
    // The head moved: nothing is sent.
    assert!(
        TanStack
            .review(dir, &repo, 7, &review, &mut result, &mut |_| {})
            .is_err()
    );
    assert!(writes(&got).is_empty());
    let review = ReviewSubmission {
        head: "abc".into(),
        ..review
    };
    let lost = TanStack
        .review(dir, &repo, 7, &review, &mut result, &mut |_| {})
        .unwrap_err();
    assert!(lost.unsure(), "{lost}");
    assert!(!result.body_posted && result.posted.is_empty());
    let sent = writes(&got);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("\"startLine\":1"), "{sent:?}");
    assert!(sent[0].contains("\"verdict\":\"changes_requested\""));

    let issue = NewIssue {
        title: "New".into(),
        labels: vec!["bug".into()],
        ..Default::default()
    };
    let half = TanStack.create_issue(dir, &repo, &issue).unwrap_err();
    assert!(half.unsure(), "{half}");
    assert!(half.to_string().contains("/issues/3 is open"), "{half}");
}

#[test]
fn a_repository_is_made_private_over_https_and_a_fork_opens_nothing() {
    let name = "tanstack::tests::a_repository_is_made_private_over_https_and_a_fork_opens_nothing";
    let Some(_) = in_child(name, &[("src", SRC)]) else {
        return;
    };
    let (at, got) = serve(answer);
    hosts(&at, false);
    let dir = Path::new("/");
    let made = TanStack.create_repository(dir, "ana/harbor", true).unwrap();
    assert_eq!(made.ssh_url, "https://source.tanstack.com/@ana/harbor.git");
    assert_eq!(made.https_url, made.ssh_url);
    let repo = repo();
    let mut fork = repo.clone();
    fork.path = "@bo/harbor".into();
    let new = NewPull {
        from: &fork,
        head: "sync",
        base: None,
        title: "Sync",
        body: "",
        draft: false,
    };
    let refused = TanStack.create(dir, &repo, &new).unwrap_err();
    assert!(refused.to_string().contains("same repository"), "{refused}");
    let sent = writes(&got);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("\"visibility\":\"private\""), "{sent:?}");
}

#[test]
fn a_switched_off_or_foreign_server_gets_no_token() {
    let name = "tanstack::tests::a_switched_off_or_foreign_server_gets_no_token";
    let Some(home) = in_child(name, &[("src", SRC)]) else {
        return;
    };
    let (at, got) = serve(answer);
    hosts(&at, false);
    assert_eq!(
        crate::pr_host_from_url("https://source.tanstack.com.example/@a/b"),
        PrHost::Other
    );
    let ours = repo();
    let mut foreign = ours.clone();
    foreign.domain = "evil.example".into();
    assert!(TanStack.pr_info(Path::new("/"), &foreign, 7).is_err());
    hosts(&at, true);
    assert!(TanStack.pr_info(Path::new("/"), &ours, 7).is_err());
    assert!(got.lock().unwrap().is_empty());
    assert!(!home.join("src.args").exists());
}
