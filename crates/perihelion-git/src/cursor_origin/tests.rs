use std::path::Path;
use std::sync::{Arc, Mutex};

use super::*;
use crate::fake_server::{Got, in_child, serve};
use crate::forge::{HostTokens, SourceHosts};

/// The `origin` program: it keeps what it was asked, knows who is signed in and hands out a
/// token.
const ORIGIN: &str = r#"echo "$@" >> "$HOME/origin.args"
case "$2" in
status) echo '{"authenticated":true,"account":{"email":"ana@example.com"}}' ;;
*) echo origin-secret ;;
esac"#;

fn hosts(at: &str, off: bool) {
    crate::set_source_hosts(Some(SourceHosts {
        off: if off {
            vec![PrHost::CursorOrigin]
        } else {
            vec![]
        },
        tokens: HostTokens {
            read: None,
            apis: vec![(PrHost::CursorOrigin, format!("http://{at}"))],
        },
        ..Default::default()
    }));
}

fn repo() -> RepoId {
    crate::repo_of_remote("https://origin.cursor.com/ana/harbor.git").unwrap()
}

const PULL: &str = r##"{"number":"7","title":"Sync","state":"open","draft":false,"body":"Body",
    "head":{"ref":"sync","sha":"abcdef1"},"base":{"ref":"main","sha":"base000"},
    "author":{"user":{"handle":"ana-a","email":"ana@example.com"}},
    "createdAt":"2026-12-01T00:00:00Z","updatedAt":"2026-12-02T00:00:00Z",
    "additions":"3","labels":[{"name":"bug","color":"#ff0000"}],
    "webUrl":"https://elsewhere.example/7",
    "stack":{"parentPullRequest":{"number":"6"}},
    "version":{"headSha":"abcdef1","baseSha":"base000",
        "potentialMergeCommit":{"state":"prepared","baseSha":"base000"}}}"##;

fn answer(line: &str) -> (u16, String, String) {
    let body = match line.split_once(' ').unwrap() {
        ("GET", "/repos/ana/harbor") => {
            r#"{"defaultBranch":"main","allowMergeCommit":false,"allowSquashMerge":true}"#
                .to_owned()
        }
        ("GET", "/repos/ana/harbor/pulls/7") => PULL.to_owned(),
        ("GET", "/repos/ana/harbor/pulls/6") => r#"{"number":6,"state":"open"}"#.to_owned(),
        ("GET", "/repos/ana/harbor/pulls?state=open&sortBy=updated&pageSize=10") => {
            format!(r#"{{"pullRequests":[{PULL}]}}"#)
        }
        // The base moved on since the merge was prepared.
        ("GET", "/repos/ana/harbor/git/ref/heads%2Fmain") => {
            r#"{"object":{"sha":"newer00"}}"#.to_owned()
        }
        ("GET", "/repos/ana/harbor/pulls/7/mergeability?expectedHeadSha=abcdef1") => {
            r#"{"verdict":"blocked","blockers":[{"kind":"merge_conflict"}]}"#.to_owned()
        }
        ("GET", "/repos/ana/harbor/commits/abcdef1/check-runs?pageSize=100") => r#"{"checkRuns":[
            {"name":"test","status":"completed","conclusion":"success",
             "detailsUrl":"https://ci.example/1"},
            {"name":"lint","status":"failing"},{"name":"e2e","status":"queued"}],
            "nextPageToken":""}"#
            .to_owned(),
        ("GET", "/repos/ana/harbor/pulls/7/commits?pageSize=100") => r#"{"commits":[
            {"sha":"abcdef1","commit":{"message":"Sync\n\nMore",
             "author":{"name":"Ana","date":"2026-12-01T00:00:00Z"}}}]}"#
            .to_owned(),
        ("GET", "/repos/ana/harbor/pulls/7/comments?pageSize=100") => r#"{"comments":[
            {"id":"c1","body":"hi","createdAt":"2026-12-01T00:00:00Z"},
            {"id":"c2","body":"why","createdAt":"2026-12-01T00:00:00Z",
             "thread":{"id":"t1","path":"a.txt","side":"left","endLine":"2",
                       "version":{"headSha":"old0000"}}}]}"#
            .to_owned(),
        ("GET", "/repos/ana/harbor/pulls/7/reviews?pageSize=100") => r#"{"reviews":[
            {"id":"r1","verdict":"approve","submittedAt":"2026-12-01T00:00:00Z"}]}"#
            .to_owned(),
        ("GET", "/repos/ana/harbor/pulls/7/files?pageSize=100") => r#"{"files":[
            {"filename":"a.txt","status":"modified","patch":"@@ -1 +1 @@\n-old\n+new"},
            {"filename":"big","status":"added"}]}"#
            .to_owned(),
        ("GET", "/namespaces") => r#"{"namespaces":[{"namespace":{"slug":"team","type":"team"}},
                {"namespace":{"slug":"ana","type":"user"}}]}"#
            .to_owned(),
        ("PATCH", "/repos/ana/harbor/pulls/7") => "{}".to_owned(),
        ("POST", "/repos/ana/harbor/pulls/7/reviews") => return (0, String::new(), String::new()),
        ("POST", "/repos/ana") => "{}".to_owned(),
        ("PATCH", "/repos/ana/harbor") => r#"{"visibility":"private"}"#.to_owned(),
        ("PATCH", "/repos/cy/harbor") => r#"{"visibility":"public"}"#.to_owned(),
        ("POST", "/repos/bo" | "/repos/cy") => "{}".to_owned(),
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
fn a_pull_request_is_read_with_the_programs_session() {
    let name = "cursor_origin::tests::a_pull_request_is_read_with_the_programs_session";
    let Some(home) = in_child(name, &[("origin", ORIGIN)]) else {
        return;
    };
    let (at, got) = serve(answer);
    hosts(&at, false);
    let dir = Path::new("/");
    let repo = repo();
    assert_eq!(
        (repo.host, repo.path.as_str()),
        (PrHost::CursorOrigin, "ana/harbor")
    );

    let detail = CursorOrigin.detail(dir, &repo, 7).unwrap();
    // The page is built here, not taken from the answer, and names the same repository.
    assert_eq!(
        detail.info.url,
        "https://cursor.com/codebase/ana/harbor/pull/7"
    );
    assert_eq!(RepoId::from_pr_url(&detail.info.url), Some(repo.clone()));
    assert_eq!(crate::ItemRef::url(&repo, 7, false), detail.info.url);
    assert_eq!(
        (detail.viewer.as_str(), detail.author.as_str()),
        ("ana-a", "ana-a")
    );
    assert_eq!(detail.mergeable, Mergeability::Conflicting);
    assert_eq!(detail.merge_methods, [MergeMethod::Squash]);
    assert_eq!(detail.additions, 3);
    let checks: Vec<_> = detail
        .checks
        .iter()
        .map(|c| (c.name.as_str(), c.status))
        .collect();
    assert_eq!(
        checks,
        [
            ("test", CheckStatus::Success),
            ("lint", CheckStatus::Failure),
            ("e2e", CheckStatus::Pending)
        ]
    );
    assert_eq!(detail.commits[0].subject, "Sync");

    let activity = CursorOrigin.activity(dir, &repo, 7).unwrap();
    assert_eq!(activity.comments.len(), 1);
    assert!(activity.threads[0].old_side && activity.threads[0].outdated);
    assert_eq!(activity.reviews[0].outcome, Some(ReviewOutcome::Approved));

    let diff = CursorOrigin.diff(dir, &repo, 7, None).unwrap();
    assert!(diff.partial);
    assert_eq!(
        diff.patch,
        "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n\
         diff --git a/big b/big\nnew file mode 100644\n"
    );

    let rows = CursorOrigin.rows(dir, &repo, "open", "", 10).unwrap();
    assert_eq!(rows[0].info.number, 7);

    assert!(
        got.lock()
            .unwrap()
            .iter()
            .all(|g| g.auth == "Bearer origin-secret")
    );
    let asked = std::fs::read_to_string(home.join("origin.args")).unwrap();
    assert!(asked.contains("auth token"), "{asked}");
    assert!(!asked.contains("origin-secret"));
    assert_eq!(
        sign_in(),
        HostSignIn::SignedIn(vec!["ana on origin.cursor.com".into()])
    );
}

#[test]
fn what_origin_cannot_do_sends_nothing_and_a_lost_write_is_not_sent_again() {
    let name = "cursor_origin::tests::what_origin_cannot_do_sends_nothing_and_a_lost_write_is_not_sent_again";
    let Some(_) = in_child(name, &[("origin", ORIGIN)]) else {
        return;
    };
    let (at, got) = serve(answer);
    hosts(&at, false);
    let dir = Path::new("/");
    let repo = repo();
    let caps = crate::host_caps(PrHost::CursorOrigin);
    assert!(!caps.issues && !caps.labels && !caps.ask_review && caps.line_comments);
    for action in [
        PrAction::AskReview("bo".into()),
        PrAction::AddLabel("bug".into()),
    ] {
        assert!(CursorOrigin.change(dir, &repo, 7, &action).is_err());
    }
    // A merge of a stacked pull request would merge the one below with it.
    let merge = PrAction::Merge {
        method: MergeMethod::Squash,
        head: "abcdef1".into(),
    };
    let refused = CursorOrigin.change(dir, &repo, 7, &merge).unwrap_err();
    assert!(refused.to_string().contains("stacked on #6"), "{refused}");
    assert!(writes(&got).is_empty());

    let review = ReviewSubmission {
        verdict: Verdict::RequestChanges,
        body: "No".into(),
        comments: vec![DraftComment {
            path: "a.txt".into(),
            line: 3,
            body: "here".into(),
            ..Default::default()
        }],
        head: "abcdef1".into(),
    };
    let mut result = ReviewResult::default();
    let lost = CursorOrigin
        .review(dir, &repo, 7, &review, &mut result, &mut |_| {})
        .unwrap_err();
    assert!(lost.unsure(), "{lost}");
    assert!(!result.body_posted && result.posted.is_empty());
    let sent = writes(&got);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("\"verdict\":\"request_changes\""));
    assert!(sent[0].contains("\"side\":\"right\""), "{sent:?}");
}

#[test]
fn a_repository_is_made_private_or_the_user_is_told_it_is_not() {
    let name = "cursor_origin::tests::a_repository_is_made_private_or_the_user_is_told_it_is_not";
    let Some(_) = in_child(name, &[("origin", ORIGIN)]) else {
        return;
    };
    let (at, got) = serve(answer);
    hosts(&at, false);
    let dir = Path::new("/");
    assert!(
        CursorOrigin
            .create_repository(dir, "ana/harbor", false)
            .is_err()
    );
    assert!(got.lock().unwrap().is_empty());

    let made = CursorOrigin
        .create_repository(dir, "ana/harbor", true)
        .unwrap();
    assert_eq!(made.https_url, "https://origin.cursor.com/ana/harbor.git");
    assert_eq!(made.ssh_url, made.https_url);
    assert_eq!(
        writes(&got),
        [
            "POST /repos/ana {\"name\":\"harbor\"}",
            "PATCH /repos/ana/harbor {\"visibility\":\"private\"}"
        ]
    );
    // It was made, and stays open to the team.
    let open = CursorOrigin
        .create_repository(dir, "bo/harbor", true)
        .unwrap_err();
    assert!(open.unsure(), "{open}");
    assert!(open.to_string().contains("may be public"), "{open}");
    // A success that does not say private is no better.
    let public = CursorOrigin
        .create_repository(dir, "cy/harbor", true)
        .unwrap_err();
    assert!(public.to_string().contains("may be public"), "{public}");
}

#[test]
fn a_switched_off_or_foreign_server_gets_no_token() {
    let name = "cursor_origin::tests::a_switched_off_or_foreign_server_gets_no_token";
    let Some(home) = in_child(name, &[("origin", ORIGIN)]) else {
        return;
    };
    let (at, got) = serve(answer);
    hosts(&at, false);
    assert_eq!(
        crate::pr_host_from_url("https://origin.cursor.com.example/a/b"),
        PrHost::Other
    );
    let ours = repo();
    let mut foreign = ours.clone();
    foreign.domain = "evil.example".into();
    assert!(CursorOrigin.pr_info(Path::new("/"), &foreign, 7).is_err());
    hosts(&at, true);
    assert!(CursorOrigin.pr_info(Path::new("/"), &ours, 7).is_err());
    assert!(got.lock().unwrap().is_empty());
    assert!(!home.join("origin.args").exists());
}
