use std::path::Path;
use std::sync::{Arc, Mutex};

use super::*;
use crate::fake_server::{Got, in_child, serve};
use crate::forge::{HostTokens, SourceHosts};

/// The `cafe` program: it keeps what it was asked and hands out a token.
const CAFE: &str = "echo \"$@\" >> \"$HOME/cafe.args\"; cat >> \"$HOME/cafe.stdin\"; \
                    echo protocol=https; echo password=cafe-secret";

fn hosts(at: &str, off: bool) {
    crate::set_source_hosts(Some(SourceHosts {
        off: if off { vec![PrHost::GitCafe] } else { vec![] },
        tokens: HostTokens {
            read: None,
            apis: vec![(PrHost::GitCafe, format!("http://{at}"))],
        },
        ..Default::default()
    }));
}

fn repo() -> RepoId {
    crate::repo_of_remote("git@git.cafe:ana/harbor.git").unwrap()
}

const PULL: &str = r#"{"id":"pr_1","number":7,"title":"Sync","state":"open","draft":false,
    "sourceBranch":"sync","targetBranch":"main","headOid":"abc","version":3,
    "author":{"kind":"local","actorId":"a1","handle":"bo"},"createdAt":"2026-12-01T00:00:00Z",
    "updatedAt":"2026-12-02T00:00:00Z","description":"Body",
    "sourceRepo":{"owner":"ana","name":"harbor"},"mergeRoute":"native"}"#;

fn answer(line: &str) -> (u16, String, String) {
    let page = |items: &str| format!(r#"{{"items":[{items}],"next":null}}"#);
    let body = match line.split_once(' ').unwrap() {
        ("GET", "/auth/principal") => r#"{"actorId":"a2","handle":"ana"}"#.to_owned(),
        ("GET", "/repos/ana/harbor") => {
            r#"{"id":"r_1","defaultBranch":"main","visibility":"private"}"#.to_owned()
        }
        ("GET", "/repos/ana/harbor/pulls/7") => PULL.to_owned(),
        ("GET", "/repos/ana/harbor/pulls/7/status") => r#"{"merge":{"conflicts":"none",
            "strategies":["merge","squash","rebase"],
            "blockers":[{"blockedStrategies":["rebase"]}]}}"#
            .to_owned(),
        ("GET", p) if p.starts_with("/repos/ana/harbor/commits/abc/checks") => page(
            r#"{"id":1,"name":"test","status":"completed","conclusion":"success"},
               {"id":2,"name":"test","status":"completed","conclusion":"failure",
                "detailsUrl":"https://github.com/ana/harbor/actions/runs/5/job/9"},
               {"id":3,"name":"lint","status":"queued"}"#,
        ),
        ("GET", p) if p.starts_with("/repos/ana/harbor/pulls/7/reviews") => page(
            r#"{"id":"v1","author":{"kind":"local","handle":"cy"},"verdict":"approve",
                "commitOid":"old","createdAt":"2026-12-01T00:00:00Z"}"#,
        ),
        ("GET", p) if p.starts_with("/repos/ana/harbor/pulls/7/reviewers") => page(""),
        ("GET", p) if p.starts_with("/repos/ana/harbor/pulls/7/labels") => {
            page(r##"{"id":"l1","name":"bug","color":"#ff0000"}"##)
        }
        ("GET", p) if p.starts_with("/repos/ana/harbor/labels") => {
            page(r#"{"id":"l1","name":"bug"},{"id":"l2","name":"ui"}"#)
        }
        ("GET", p) if p.starts_with("/repos/ana/harbor/pulls/7/changes") => {
            r#"{"version":3,"headOid":"abc","comparisonBaseOid":"base","next":null,"items":[
                {"path":"a.txt","status":"modified","additions":1,"deletions":1},
                {"path":"big","status":"added","additions":900,"deletions":0,"tooLarge":true}]}"#
                .to_owned()
        }
        ("POST", "/repos/ana/harbor/pulls/7/diff-files") => {
            r#"{"version":3,"headOid":"abc","comparisonBaseOid":"base","items":[
                {"path":"a.txt","status":"modified","additions":1,"deletions":1,"hunks":[
                {"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,"lines":[
                {"origin":"-","content":"old\n"},{"origin":"+","content":"new"}]}]}]}"#
                .to_owned()
        }
        ("GET", p) if p.starts_with("/repos/ana/harbor/commit?ref=") => {
            r#"{"oid":"tip"}"#.to_owned()
        }
        ("POST", "/repos/ana/harbor/pulls/7/merge") => r#"{"state":"accepted"}"#.to_owned(),
        ("PUT", "/repos/ana/harbor/pulls/7/labels") => "{}".to_owned(),
        ("GET", p) if p.starts_with("/repos/ana/harbor/ci/github/checks/9/log") => {
            r#"{"content":"boom\n","truncated":false}"#.to_owned()
        }
        ("POST", "/repos/ana/harbor/pulls/7/reviews") => return (0, String::new(), String::new()),
        ("GET", p) if p.starts_with("/repos/ana/harbor/issues/?") => page(
            r#"{"number":2,"title":"Broken","stateType":"open","author":{"kind":"local",
                "handle":"bo"},"labels":[{"name":"bug","color":"ff0000"}]}"#,
        ),
        ("POST", "/orgs/ana/repos") => {
            r#"{"state":"pending","owner":"ana","name":"harbor","repoId":"r_9"}"#.to_owned()
        }
        ("GET", "/orgs/ana/admissions/r_9") => {
            r#"{"state":"complete","owner":"ana","name":"harbor","repoId":"r_9"}"#.to_owned()
        }
        _ => return (404, String::new(), r#"{"title":"not found"}"#.to_owned()),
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
    let name = "gitcafe::tests::a_pull_request_is_read_and_merged_with_the_programs_token";
    let Some(home) = in_child(name, &[("cafe", CAFE)]) else {
        return;
    };
    let (at, got) = serve(answer);
    hosts(&at, false);
    let dir = Path::new("/");
    let repo = repo();
    assert_eq!(
        (repo.host, repo.path.as_str()),
        (PrHost::GitCafe, "ana/harbor")
    );

    let detail = GitCafe.detail(dir, &repo, 7).unwrap();
    assert_eq!(detail.info.url, "https://git.cafe/ana/harbor/pulls/7");
    assert_eq!(RepoId::from_pr_url(&detail.info.url), Some(repo.clone()));
    assert_eq!(detail.viewer, "ana");
    assert!(detail.is_private && !detail.is_fork && detail.can_write);
    assert_eq!(detail.mergeable, Mergeability::Mergeable);
    assert_eq!(
        detail.merge_methods,
        [MergeMethod::Merge, MergeMethod::Squash]
    );
    // The newer run of `test` counts, and an unfinished check is not passed.
    let checks: Vec<_> = detail
        .checks
        .iter()
        .map(|c| (c.name.as_str(), c.status))
        .collect();
    assert_eq!(
        checks,
        [
            ("test", CheckStatus::Failure),
            ("lint", CheckStatus::Pending)
        ]
    );
    // An approval of an older commit says so.
    assert_eq!(detail.reviewers[0].login, "cy");
    assert!(detail.reviewers[0].stale);
    assert_eq!(detail.changed_files, 2);

    let diff = GitCafe.diff(dir, &repo, 7, None).unwrap();
    assert_eq!(
        diff.patch,
        "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-old\n+new\n\
         \\ No newline at end of file\ndiff --git a/big b/big\nnew file mode 100644\n"
    );
    assert_eq!(diff.omitted[0].path, "big");

    GitCafe
        .change(dir, &repo, 7, &PrAction::AddLabel("ui".into()))
        .unwrap();
    let merge = PrAction::Merge {
        method: MergeMethod::Squash,
        head: "abc".into(),
    };
    let error = GitCafe.change(dir, &repo, 7, &merge).unwrap_err();
    assert!(error.unsure(), "an accepted merge is not yet done: {error}");
    let sent = writes(&got);
    assert!(
        sent.contains(&"PUT /repos/ana/harbor/pulls/7/labels {\"expectedVersion\":3,\"labelIds\":[\"l1\",\"l2\"]}".to_owned()),
        "{sent:?}"
    );
    let merged = sent.last().unwrap();
    assert!(merged.starts_with("POST /repos/ana/harbor/pulls/7/merge"));
    assert!(merged.contains("\"baseOid\":\"tip\""), "{merged}");
    assert!(merged.contains("\"strategy\":\"squash\""), "{merged}");

    // A fork's branch is fetched from the fork: GitCafe keeps no refs for pull requests.
    assert_eq!(
        GitCafe.fork_head(&repo, 7).unwrap(),
        (Some("ana/harbor".to_owned()), "refs/heads/sync".to_owned())
    );

    let failed = crate::PrCheck {
        name: "test".into(),
        state: "FAILURE".into(),
        link: Some(detail.checks[0].link.clone()),
    };
    let logs = crate::failed_check_logs(&home, Some(&repo), &[failed], 1000);
    assert_eq!(logs, "=== test (FAILURE) ===\nboom");

    assert!(
        got.lock()
            .unwrap()
            .iter()
            .all(|g| g.auth == "Bearer cafe-secret")
    );
    let asked = std::fs::read_to_string(home.join("cafe.args")).unwrap();
    assert!(
        asked.starts_with("auth http credential --host https://git.cafe/api get"),
        "{asked}"
    );
    assert!(!asked.contains("cafe-secret"));
    let stdin = std::fs::read_to_string(home.join("cafe.stdin")).unwrap();
    assert!(
        stdin.starts_with("protocol=https\nhost=git.cafe\n"),
        "{stdin}"
    );
}

#[test]
fn what_gitcafe_cannot_do_sends_nothing_and_a_lost_write_is_not_sent_again() {
    let name =
        "gitcafe::tests::what_gitcafe_cannot_do_sends_nothing_and_a_lost_write_is_not_sent_again";
    let Some(_) = in_child(name, &[("cafe", CAFE)]) else {
        return;
    };
    let (at, got) = serve(answer);
    hosts(&at, false);
    let dir = Path::new("/");
    let repo = repo();

    let issues = GitCafe
        .issues(
            dir,
            &repo,
            IssueState::Open,
            "",
            &IssueFilter::default(),
            20,
        )
        .unwrap();
    assert_eq!(issues[0].url, "https://git.cafe/ana/harbor/issues/2");
    assert!(!crate::host_caps(PrHost::GitCafe).issue_writes);
    assert!(
        GitCafe
            .change_issue(dir, &repo, 2, &IssueAction::Close)
            .is_err()
    );
    let line = crate::DraftComment {
        path: "a.txt".into(),
        line: 1,
        body: "here".into(),
        ..Default::default()
    };
    let mut review = ReviewSubmission {
        verdict: Verdict::Approve,
        body: "Fine".into(),
        comments: vec![line],
        head: "abc".into(),
    };
    let mut result = ReviewResult::default();
    let refused = GitCafe.review(dir, &repo, 7, &review, &mut result, &mut |_| {});
    assert!(refused.unwrap_err().to_string().contains("line comments"));
    assert!(writes(&got).is_empty());

    // The answer is lost: it is sent once, and nothing says it was posted.
    review.comments.clear();
    let lost = GitCafe
        .review(dir, &repo, 7, &review, &mut result, &mut |_| {})
        .unwrap_err();
    assert!(lost.unsure(), "{lost}");
    assert!(!result.body_posted);
    assert_eq!(writes(&got).len(), 1);
}

#[test]
fn a_repository_is_made_private_and_waited_for() {
    let name = "gitcafe::tests::a_repository_is_made_private_and_waited_for";
    let Some(_) = in_child(name, &[("cafe", CAFE)]) else {
        return;
    };
    let (at, got) = serve(answer);
    hosts(&at, false);
    let made = GitCafe
        .create_repository(Path::new("/"), "ana/harbor", true)
        .unwrap();
    assert_eq!(made.ssh_url, "ssh@git.cafe:ana/harbor.git");
    assert_eq!(made.https_url, "https://git.cafe/ana/harbor.git");
    let sent = writes(&got);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("\"visibility\":\"private\""), "{sent:?}");
}

#[test]
fn a_switched_off_or_foreign_server_gets_no_token() {
    let name = "gitcafe::tests::a_switched_off_or_foreign_server_gets_no_token";
    let Some(home) = in_child(name, &[("cafe", CAFE)]) else {
        return;
    };
    let (at, got) = serve(answer);
    hosts(&at, false);
    // Only the two servers' own names are GitCafe.
    assert_eq!(
        crate::pr_host_from_url("https://git.cafe.example.com/a/b"),
        PrHost::Other
    );
    let ours = repo();
    let mut foreign = ours.clone();
    foreign.domain = "evil.example".into();
    assert!(GitCafe.pr_info(Path::new("/"), &foreign, 7).is_err());
    hosts(&at, true);
    assert!(GitCafe.pr_info(Path::new("/"), &ours, 7).is_err());
    assert!(got.lock().unwrap().is_empty());
    assert!(!home.join("cafe.args").exists());
}
