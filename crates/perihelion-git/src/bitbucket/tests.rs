use std::sync::Arc;

use serde_json::{Value, json};

use crate::fake_server::{Got, in_child, serve};
use crate::{
    BitbucketAccounts, BitbucketToken, DraftComment, PrAction, PrHost, RepoId, ReviewSubmission,
    SourceHosts, Verdict,
};

const HEAD: &str = "0123456789012345678901234567890123456789";

fn signed_in(server: &str, cloud_api: &str) {
    crate::set_source_hosts(Some(SourceHosts {
        off: Vec::new(),
        bitbucket: BitbucketAccounts {
            server: server.to_owned(),
            email: "me@example.com".to_owned(),
            cloud_api: cloud_api.to_owned(),
            read_token: Some(Arc::new(|which| {
                Ok(match which {
                    BitbucketToken::Access => String::new(),
                    BitbucketToken::Api => "api-secret".to_owned(),
                    BitbucketToken::Server => "server-secret".to_owned(),
                })
            })),
        },
        ..Default::default()
    }));
}

fn review(verdict: Verdict) -> ReviewSubmission {
    ReviewSubmission {
        verdict,
        body: "fine".to_owned(),
        head: HEAD.to_owned(),
        comments: vec![DraftComment {
            id: 7,
            path: "a.rs".to_owned(),
            line: 2,
            body: "here".to_owned(),
            ..DraftComment::default()
        }],
    }
}

fn posts(got: &[Got]) -> Vec<String> {
    got.iter()
        .filter(|g| !g.line.starts_with("GET"))
        .map(|g| g.line.clone())
        .collect()
}

fn ok(v: Value) -> (u16, String, String) {
    (200, String::new(), v.to_string())
}

fn cloud_pull() -> Value {
    json!({
        "id": 3, "title": "Add x", "description": "why", "state": "OPEN", "draft": false,
        "author": {"nickname": "ana"},
        "source": {"branch": {"name": "feat"}, "commit": {"hash": &HEAD[..12]},
                   "repository": {"full_name": "w/r"}},
        "destination": {"branch": {"name": "main"}, "repository": {"full_name": "w/r"}},
        "created_on": "2026-01-01T00:00:00Z", "updated_on": "2026-01-02T00:00:00Z",
        "participants": [{"user": {"nickname": "bo"}, "approved": true, "role": "REVIEWER"}],
        "links": {"html": {"href": "https://bitbucket.org/w/r/pull-requests/3"}},
    })
}

fn cloud_answer(line: &str) -> (u16, String, String) {
    let (method, target) = line.split_once(' ').unwrap_or_default();
    let path = target.split('?').next().unwrap_or_default();
    let values = |v: Value| ok(json!({ "values": v }));
    match (method, path) {
        ("GET", "/2.0/repositories/w/r/pullrequests/3") => ok(cloud_pull()),
        ("GET", "/2.0/repositories/w/r") => ok(json!({"is_private": true})),
        ("GET", "/2.0/repositories/w/r/commit/012345678901") => ok(json!({"hash": HEAD})),
        ("GET", "/2.0/user") => ok(json!({"nickname": "me"})),
        ("GET", "/2.0/repositories/w/r/pullrequests/3/statuses") => {
            values(json!([{"name": "ci", "state": "FAILED", "url": "https://ci"}]))
        }
        ("GET", "/2.0/repositories/w/r/pullrequests/3/commits") => {
            values(json!([{"hash": HEAD, "message": "one\ntwo", "author": {"raw": "a <a@b>"}}]))
        }
        ("GET", "/2.0/repositories/w/r/pullrequests/3/diffstat") => {
            values(json!([{"status": "modified", "lines_added": 2, "lines_removed": 1}]))
        }
        ("GET", "/2.0/repositories/w/r/pullrequests/3/conflicts") => {
            values(json!([{"path": "a.rs"}]))
        }
        ("GET", "/2.0/repositories/w/r/pullrequests/3/comments") => values(json!([
            {"id": 1, "content": {"raw": "on a line"}, "user": {"nickname": "bo"},
             "inline": {"path": "a.rs", "to": 2}},
            {"id": 2, "content": {"raw": "answer"}, "user": {"nickname": "ana"},
             "parent": {"id": 1}},
            {"id": 3, "content": {"raw": "in all"}, "user": {"nickname": "bo"}},
        ])),
        // Sent on to the diff of the commits, on the same server.
        ("GET", "/2.0/repositories/w/r/pullrequests/3/diff") => (
            302,
            "Location: /2.0/repositories/w/r/diff/spec\r\n".to_owned(),
            String::new(),
        ),
        ("GET", "/2.0/repositories/w/r/diff/spec") => {
            (200, String::new(), "diff --git a/a.rs b/a.rs\n".to_owned())
        }
        ("GET", "/2.0/repositories/w/r/diff/abcdef0") => (
            302,
            "Location: http://localhost:1/stolen\r\n".to_owned(),
            String::new(),
        ),
        ("POST", "/2.0/repositories/w/r/pullrequests/3/comments") => ok(json!({})),
        ("POST", "/2.0/repositories/w/r/pullrequests/3/approve") => {
            (502, String::new(), String::new())
        }
        _ => (404, String::new(), String::new()),
    }
}

#[test]
fn cloud_is_read_and_written_with_its_token_and_nothing_is_sent_twice() {
    let Some(home) = in_child(
        "bitbucket::tests::cloud_is_read_and_written_with_its_token_and_nothing_is_sent_twice",
        &[],
    ) else {
        return;
    };
    let (at, got) = serve(cloud_answer);
    signed_in("", &format!("http://{at}/2.0"));
    let repo = RepoId {
        host: PrHost::Bitbucket,
        domain: "bitbucket.org".to_owned(),
        path: "w/r".to_owned(),
    };

    let detail = crate::pr_detail_in(&home, Some(&repo), 3).unwrap();
    assert_eq!(detail.info.head_sha, HEAD);
    assert_eq!((detail.additions, detail.deletions), (2, 1));
    assert_eq!(detail.viewer, "me");
    assert_eq!(detail.checks.len(), 1);
    assert_eq!(detail.reviewers[0].login, "bo");
    // A vote decides no review, and only the conflicts route says the merge would fail.
    assert_eq!(detail.decision, None);
    assert_eq!(detail.mergeable, crate::Mergeability::Conflicting);
    let activity = crate::pr_activity(&home, &repo, 3).unwrap();
    assert_eq!(activity.threads[0].notes.len(), 2);
    assert_eq!(activity.comments[0].body, "in all");
    assert_eq!(activity.reviews.len(), 1);
    let diff = crate::pr_diff(&home, &repo, 3, None).unwrap();
    assert!(diff.patch.starts_with("diff --git"), "{}", diff.patch);
    let away = crate::pr_diff(&home, &repo, 3, Some("abcdef0")).unwrap_err();
    assert!(away.to_string().contains("another server"), "{away}");

    // The comments are posted, then the approval is lost: it is not sent again.
    let sent = crate::submit_review(&home, &repo, 3, &review(Verdict::Approve), &mut |_| {});
    let sent = sent.unwrap();
    assert_eq!(sent.posted, [7]);
    assert!(sent.body_posted);
    assert!(sent.error.unwrap().unsure);
    let got = got.lock().unwrap();
    assert_eq!(
        posts(&got),
        [
            "POST /2.0/repositories/w/r/pullrequests/3/comments",
            "POST /2.0/repositories/w/r/pullrequests/3/comments",
            "POST /2.0/repositories/w/r/pullrequests/3/approve",
        ]
    );
    // `me@example.com:api-secret`, and the token nowhere but the header.
    assert!(
        got.iter()
            .all(|g| g.auth == "Basic bWVAZXhhbXBsZS5jb206YXBpLXNlY3JldA=="),
        "{got:?}"
    );
    assert!(got.iter().all(|g| !g.line.contains("secret")));
    assert!(got.iter().all(|g| !g.body.contains("secret")));
}

fn server_pull(at: &str) -> Value {
    let side = |branch: &str, sha: &str| {
        json!({"displayId": branch, "id": format!("refs/heads/{branch}"), "latestCommit": sha,
               "repository": {"id": 1, "slug": "r", "project": {"key": "KEY"}}})
    };
    json!({
        "id": 3, "version": 5, "title": "Add x", "description": "why", "state": "OPEN",
        "createdDate": 1_767_225_600_000_u64, "updatedDate": 1_767_225_600_000_u64,
        "fromRef": side("feat", HEAD), "toRef": side("main", "def"),
        "author": {"user": {"name": "ana"}},
        "reviewers": [{"user": {"name": "bo"}, "status": "NEEDS_WORK", "role": "REVIEWER"}],
        "links": {"self": [{"href": format!("http://{at}/bitbucket/projects/KEY/repos/r/pull-requests/3")}]},
    })
}

fn server_answer(at: &str, line: &str) -> (u16, String, String) {
    let (method, target) = line.split_once(' ').unwrap_or_default();
    let path = target.split('?').next().unwrap_or_default();
    let path = path.strip_prefix("/bitbucket/rest/").unwrap_or(path);
    let values = |v: Value| ok(json!({ "values": v, "isLastPage": true }));
    match (method, path) {
        ("GET", "api/latest/application-properties") => {
            (200, "X-AUSERNAME: me\r\n".to_owned(), "{}".to_owned())
        }
        ("GET", "api/latest/projects/KEY/repos/r/pull-requests/3") => ok(server_pull(at)),
        ("GET", "api/latest/projects/KEY/repos/r") => ok(json!({"public": false})),
        ("GET", "api/latest/repos") => values(json!([{"slug": "r"}])),
        ("GET", "api/latest/projects/KEY/repos/r/pull-requests/3/commits") => {
            values(json!([{"id": HEAD, "message": "one", "author": {"name": "ana"}}]))
        }
        ("GET", "api/latest/projects/KEY/repos/r/pull-requests/3/merge") => {
            ok(json!({"conflicted": true}))
        }
        ("GET", "api/latest/projects/KEY/repos/r/settings/pull-requests") => ok(json!(
            {"mergeConfig": {"strategies": [{"id": "squash", "enabled": true}]}}
        )),
        ("GET", "api/latest/projects/KEY/repos/r/pull-requests/3/diff") => (
            200,
            String::new(),
            "diff --git src://a.rs dst://a.rs\n--- src://a.rs\n+++ dst://a.rs\n@@ -1,2 +1,3 @@\n \
             one\n+two\n three\n"
                .to_owned(),
        ),
        ("GET", "api/latest/users") => values(json!([{"name": "me", "slug": "me"}])),
        ("GET", p) if p.starts_with("build-status/") => values(json!([])),
        ("POST", "api/latest/projects/KEY/repos/r/pull-requests/3/comments") => ok(json!({})),
        ("POST", "api/latest/projects/KEY/repos/r/pull-requests/3/merge") => ok(json!({})),
        ("PUT", "api/latest/projects/KEY/repos/r/pull-requests/3/participants/me") => ok(json!({})),
        _ => (404, String::new(), String::new()),
    }
}

#[test]
fn a_data_center_server_under_a_path_is_read_and_written_with_its_own_token() {
    let Some(home) = in_child(
        "bitbucket::tests::a_data_center_server_under_a_path_is_read_and_written_with_its_own_token",
        &[],
    ) else {
        return;
    };
    let own = Arc::new(std::sync::Mutex::new(String::new()));
    let address = own.clone();
    let (at, got) = serve(move |line| server_answer(&address.lock().unwrap(), line));
    own.lock().unwrap().clone_from(&at);
    signed_in(&format!("http://{at}/bitbucket"), "");

    // A clone URL over `ssh` names the same repository as the web address.
    let repo = crate::repo_of_remote("ssh://git@127.0.0.1:7999/key/r.git").unwrap();
    assert_eq!(
        (repo.domain.as_str(), repo.path.as_str()),
        (at.as_str(), "KEY/r")
    );
    assert_eq!(repo.host, PrHost::Bitbucket);

    let detail = crate::pr_detail_in(&home, Some(&repo), 3).unwrap();
    assert_eq!(detail.viewer, "me");
    assert_eq!(detail.created_at, "2026-01-01T00:00:00Z");
    assert_eq!(detail.mergeable, crate::Mergeability::Conflicting);
    assert_eq!(detail.merge_methods, [crate::MergeMethod::Squash]);
    assert!(detail.can_write);
    let diff = crate::pr_diff(&home, &repo, 3, None).unwrap();
    assert!(
        diff.patch
            .starts_with("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n")
    );

    let sent = crate::submit_review(
        &home,
        &repo,
        3,
        &review(Verdict::RequestChanges),
        &mut |_| {},
    );
    let sent = sent.unwrap();
    assert!(sent.error.is_none(), "{:?}", sent.error);
    let merge = PrAction::Merge {
        method: crate::MergeMethod::Squash,
        head: HEAD.to_owned(),
    };
    crate::run_pr_change_with(&home, &repo, 3, &merge, false).unwrap();

    let got = got.lock().unwrap();
    assert!(
        got.iter().all(|g| g.auth == "Bearer server-secret"),
        "{got:?}"
    );
    let line = got.iter().find(|g| g.body.contains("anchor")).unwrap();
    assert!(
        line.body.contains("\"lineType\":\"ADDED\""),
        "{}",
        line.body
    );
    // The verdict names the commit the user saw.
    assert!(
        got.iter().any(|g| g.line.ends_with("/participants/me")
            && g.body
                .contains(&format!("\"lastReviewedCommit\":\"{HEAD}\""))),
        "{got:?}"
    );
    assert!(
        got.iter()
            .any(|g| g.line.ends_with("/pull-requests/3/merge?version=5")
                && g.body.contains("\"strategyId\":\"squash\"")),
        "{got:?}"
    );
}
