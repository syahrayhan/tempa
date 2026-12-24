//! A pull request for the sample chat without a network. `TEMPA_PR` picks the state: `ready`,
//! `loading`, `none`, `failed`, `conflict` or `long`. A fake `gh` and `glab` are put first on
//! `PATH` and answer from files in the throwaway folder; the remote name never resolves.

use std::path::Path;

use serde_json::{Value, json};

const HEAD: &str = "4f2a9c1d7b3e5a8f0c6d2b4e9a1f7c3d5e8b0a2c";
const URL: &str = "https://github.example.invalid/harbor/app/pull/128";

/// The state asked for, `None` to leave the example without pull requests.
pub fn state() -> Option<String> {
    std::env::var("TEMPA_PR").ok().filter(|s| !s.is_empty())
}

/// Puts the fake CLIs on `PATH`. Call before any thread is started.
#[cfg(unix)]
pub fn install(root: &Path, state: &str) {
    use std::os::unix::fs::PermissionsExt as _;

    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).expect("create the fake CLI folder");
    let write = |name: &str, text: String| {
        std::fs::write(bin.join(name), text).expect("write a fixture");
    };
    write("view.json", view(state).to_string());
    write("repo.json", repo().to_string());
    write("activity.json", activity().to_string());
    write("list.json", list(state).to_string());
    let view_command = match state {
        "loading" => "sleep 30".to_string(),
        "none" => "echo 'no pull requests found for branch' >&2; exit 1".to_string(),
        "failed" => "echo 'HTTP 503: Service Unavailable' >&2; exit 1".to_string(),
        _ => "cat \"$dir/view.json\"".to_string(),
    };
    let script = format!(
        "#!/bin/sh\ndir=\"$(dirname \"$0\")\"\ncase \"$*\" in\n  \
         \"pr view\"*) {view_command} ;;\n  \
         \"pr list\"*) cat \"$dir/list.json\" ;;\n  \
         *graphql*reviewThreads*) cat \"$dir/activity.json\" ;;\n  \
         *graphql*) cat \"$dir/repo.json\" ;;\n  \
         *) echo '[]' ;;\nesac\n"
    );
    for name in ["gh", "glab"] {
        write(name, script.clone());
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o700))
            .expect("make the fake CLI runnable");
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(bin).chain(std::env::split_paths(&path));
    let path = std::env::join_paths(paths).expect("join PATH");
    // SAFETY: called at the start of `main`, while this is the only thread.
    unsafe { std::env::set_var("PATH", path) };
}

#[cfg(not(unix))]
pub fn install(_: &Path, _: &str) {
    panic!("TEMPA_PR needs a Unix shell for its fake CLI");
}

fn title(state: &str) -> &'static str {
    if state == "long" {
        "Queue every offline edit in IndexedDB and replay it in order when the connection \
         returns, including edits made while a replay is already running"
    } else {
        "Sync offline edits on reconnect"
    }
}

fn view(state: &str) -> Value {
    let head_branch = if state == "long" {
        "feat/offline-sync-with-a-very-long-branch-name-that-has-to-be-cut"
    } else {
        "feat/offline-sync"
    };
    let check = |name: &str, status: &str, conclusion: &str| {
        json!({"__typename": "CheckRun", "name": name, "workflowName": "CI", "status": status,
            "conclusion": conclusion, "startedAt": "2026-12-24T10:00:00Z",
            "detailsUrl": format!("{URL}/checks/{name}")})
    };
    let conflict = state == "conflict";
    json!({
        "number": 128,
        "title": title(state),
        "url": URL,
        "state": "OPEN",
        "isDraft": false,
        "body": "Notes typed offline were lost on reload.\n\n- Every edit goes to **IndexedDB** before it is sent.\n- On reconnect the queue drains oldest first.\n\n```ts\nawait queue.drain();\n```",
        "author": {"login": "ana"},
        "createdAt": "2026-12-23T08:00:00Z",
        "updatedAt": "2026-12-25T06:00:00Z",
        "mergedAt": null,
        "closedAt": null,
        "headRefName": head_branch,
        "headRefOid": HEAD,
        "baseRefName": "main",
        "additions": 214,
        "deletions": 37,
        "changedFiles": 6,
        "labels": [{"name": "offline", "color": "1d76db"}, {"name": "needs review", "color": "fbca04"}],
        "reviewRequests": [{"__typename": "User", "login": "cat"}],
        "reviewDecision": "REVIEW_REQUIRED",
        "mergeable": if conflict { "CONFLICTING" } else { "MERGEABLE" },
        "mergeStateStatus": if conflict { "DIRTY" } else { "BEHIND" },
        "statusCheckRollup": [
            check("typecheck", "COMPLETED", "SUCCESS"),
            check("unit tests", "COMPLETED", "FAILURE"),
            check("end to end", "IN_PROGRESS", ""),
            check("lint", "COMPLETED", "SUCCESS"),
        ],
        "autoMergeRequest": null,
        "isCrossRepository": false,
    })
}

fn repo() -> Value {
    let commit = |oid: &str, subject: &str| {
        json!({"commit": {"oid": oid, "messageHeadline": subject,
            "committedDate": "2026-12-24T09:00:00Z",
            "authors": {"nodes": [{"name": "Ana", "user": {"login": "ana"}}]}}})
    };
    json!({"data": {"viewer": {"login": "ben"}, "repository": {
        "isPrivate": true,
        "mergeCommitAllowed": true,
        "squashMergeAllowed": true,
        "rebaseMergeAllowed": true,
        "autoMergeAllowed": false,
        "viewerPermission": "WRITE",
        "pullRequest": {
            "latestReviews": {"nodes": [{"author": {"login": "bo"}, "state": "CHANGES_REQUESTED",
                "commit": {"oid": HEAD}}]},
            "commits": {"totalCount": 2, "nodes": [
                commit("1111111111111111111111111111111111111111", "Queue edits locally"),
                commit(HEAD, "Replay the queue on reconnect"),
            ]},
            "head": {"nodes": []},
        },
    }}})
}

fn activity() -> Value {
    let author = |login: &str, kind: &str| json!({"__typename": kind, "login": login});
    json!({"data": {"repository": {"pullRequest": {
        "reviewThreads": {"pageInfo": {"hasNextPage": false}, "nodes": [{
            "id": "PRRT_1", "isResolved": false, "isOutdated": false, "path": "src/queue.ts",
            "line": 4, "diffSide": "RIGHT",
            "comments": {"pageInfo": {"hasNextPage": false}, "nodes": [
                {"id": "C1", "body": "What happens if `open()` fails here?",
                 "createdAt": "2026-12-24T11:00:00Z", "url": URL, "authorAssociation": "MEMBER",
                 "author": author("bo", "User")},
                {"id": "C2", "body": "It rejects, and the edit stays in the input.",
                 "createdAt": "2026-12-24T12:00:00Z", "url": URL, "authorAssociation": "OWNER",
                 "author": author("ana", "User")},
            ]},
        }]},
        "reviews": {"pageInfo": {"hasPreviousPage": false}, "nodes": [
            {"id": "R1", "state": "CHANGES_REQUESTED",
             "body": "Please handle a full storage quota.",
             "submittedAt": "2026-12-24T11:30:00Z", "url": URL, "authorAssociation": "MEMBER",
             "commit": {"oid": HEAD}, "author": author("bo", "User")},
        ]},
        "comments": {"pageInfo": {"hasPreviousPage": false}, "nodes": [
            {"id": "I1", "body": "Tried it on a slow connection, works for me.",
             "createdAt": "2026-12-23T15:00:00Z", "url": URL, "isMinimized": false,
             "authorAssociation": "NONE", "author": author("eve", "User")},
        ]},
    }}}})
}

fn list(state: &str) -> Value {
    let pr = |number: u64, title: &str, head: &str| {
        json!({"number": number, "title": title, "url": URL, "state": "OPEN", "isDraft": false,
            "headRefName": head, "baseRefName": "main", "headRefOid": HEAD})
    };
    json!([
        pr(128, title(state), "feat/offline-sync"),
        pr(127, "Export notes as CSV", "feat/csv-export"),
    ])
}
