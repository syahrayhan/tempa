//! A pull request for the sample chat without a network. `PERIHELION_PR` picks the state: `ready`,
//! `loading`, `none`, `failed`, `conflict`, `long`, `review` (line comments waiting), `moved`
//! (waiting comments written on an older commit), `unread` (the diff and the conversation cannot
//! be read) or `empty`. A fake `gh` and `glab` are put first on `PATH` and answer from files in
//! the throwaway folder; the remote name never resolves.

use std::path::Path;

use perihelion_engine::{Engine, PrDrafts};
use perihelion_git::{DraftComment, RepoId};
use serde_json::{Value, json};

/// Two changed files and a test; line 4 of the first has a conversation.
const PATCH: &str = "\
diff --git a/src/queue.ts b/src/queue.ts
--- a/src/queue.ts
+++ b/src/queue.ts
@@ -1,6 +1,10 @@
 import { open } from './db';
 
 export async function drain() {
-  return send(memory);
+  const db = await open();
+  for (const edit of await db.all()) {
+    await send(edit);
+    await db.delete(edit.id);
+  }
 }
 
diff --git a/src/db.ts b/src/db.ts
new file mode 100644
--- /dev/null
+++ b/src/db.ts
@@ -0,0 +1,3 @@
+export function open() {
+  return indexedDB.open('notes', 1);
+}
diff --git a/tests/queue.test.ts b/tests/queue.test.ts
--- a/tests/queue.test.ts
+++ b/tests/queue.test.ts
@@ -1 +1 @@
-it('sends', send);
+it('sends every queued edit in order', drain);
";

const HEAD: &str = "4f2a9c1d7b3e5a8f0c6d2b4e9a1f7c3d5e8b0a2c";
const URL: &str = "https://github.example.invalid/harbor/app/pull/128";

/// The state asked for, `None` to leave the example without pull requests.
pub fn state() -> Option<String> {
    std::env::var("PERIHELION_PR")
        .ok()
        .filter(|s| !s.is_empty())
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
    write("repo.json", repo(state).to_string());
    write("activity.json", activity(state).to_string());
    let patch = if state == "empty" { "" } else { PATCH };
    write("diff.patch", patch.to_string());
    write(
        "head.json",
        json!({"id": "PR_1", "state": "OPEN", "headRefOid": HEAD}).to_string(),
    );
    write(
        "people.json",
        json!([{"login": "ana"}, {"login": "bo"}, {"login": "cat"}, {"login": "dee"}]).to_string(),
    );
    write(
        "labels.json",
        json!([{"name": "offline", "color": "1d76db"}, {"name": "needs review",
            "color": "fbca04"}, {"name": "bug", "color": "d73a4a"}])
        .to_string(),
    );
    write("list.json", list(state).to_string());
    write("issues.json", issues().to_string());
    write("user.json", json!({"login": "ben"}).to_string());
    write(
        "issue.json",
        json!({"number": 122, "title": "Search should find text in titles", "state": "open",
            "body": "Only the text of a note is searched.", "html_url": URL,
            "user": {"login": "dee"}})
        .to_string(),
    );
    let group = |content, count, mine| json!({"content": content, "viewerHasReacted": mine, "reactors": {"totalCount": count}});
    write(
        "reactions.json",
        json!({"data": {"repository": {"pullRequest": {"id": "PR_1",
            "reactionGroups": [group("HEART", 2, true), group("ROCKET", 1, false)],
            "comments": {"nodes": []}}}}})
        .to_string(),
    );
    let view_command = match state {
        "loading" => "sleep 30".to_string(),
        "none" => "echo 'no pull requests found for branch' >&2; exit 1".to_string(),
        "failed" => "echo 'HTTP 503: Service Unavailable' >&2; exit 1".to_string(),
        _ => "cat \"$dir/view.json\"".to_string(),
    };
    let unread = "echo 'HTTP 503: Service Unavailable' >&2; exit 1";
    let (diff_command, activity_command) = if state == "unread" {
        (unread, unread)
    } else {
        ("cat \"$dir/diff.patch\"", "cat \"$dir/activity.json\"")
    };
    let script = format!(
        "#!/bin/sh\ndir=\"$(dirname \"$0\")\"\ncase \"$*\" in\n  \
         \"pr view\"*\"--json id,state,headRefOid\"*) cat \"$dir/head.json\" ;;\n  \
         \"pr view\"*) {view_command} ;;\n  \
         \"repo view\"*) echo '{{\"url\":\"https://github.example.invalid/harbor/app\"}}' ;;\n  \
         \"pr diff\"*) {diff_command} ;;\n  \
         *collaborators*) cat \"$dir/people.json\" ;;\n  \
         *labels?per_page*) cat \"$dir/labels.json\" ;;\n  \
         \"pr list\"*) cat \"$dir/list.json\" ;;\n  \
         \"issue list\"*) cat \"$dir/issues.json\" ;;\n  \
         \"api --hostname\"*\" user\") cat \"$dir/user.json\" ;;\n  \
         *issues/122/comments*|*issues/130/comments*) echo '[]' ;;\n  \
         *issues/122*|*issues/130*) cat \"$dir/issue.json\" ;;\n  \
         *graphql*reactionGroups*) cat \"$dir/reactions.json\" ;;\n  \
         *graphql*reviewThreads*) {activity_command} ;;\n  \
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

/// Line comments waiting for their review, for the states that show one being written.
pub fn seed(engine: &Engine, state: &str) {
    if !matches!(state, "review" | "moved") {
        return;
    }
    let written = if state == "moved" {
        "1111111111111111111111111111111111111111"
    } else {
        HEAD
    };
    // The first still finds its line in the newer diff, the second no longer does.
    let comment = |id, line, row: &str, body: &str| DraftComment {
        id,
        path: "src/queue.ts".into(),
        old_path: None,
        line,
        old_side: false,
        start_line: None,
        start_old_side: false,
        other_line: None,
        body: body.into(),
        head: written.into(),
        quoted: vec![row.into()],
        // What is around the first one, which it is told by.
        before: vec!["+    await send(edit);".into()],
        after: vec!["+  }".into()],
        old_lines: vec![None; 3],
        alone: true,
        moved_from: None,
    };
    let drafts = PrDrafts {
        comments: vec![
            comment(
                1,
                // On the older head the row sat one line higher.
                if state == "moved" { 6 } else { 7 },
                "+    await db.delete(edit.id);",
                "Delete only after the server has answered.",
            ),
            comment(
                2,
                40,
                "+    await retry(edit);",
                "Retry with a backoff here.",
            ),
        ],
        summary: "Two small things before this goes in.".into(),
        ..PrDrafts::default()
    };
    let repository = RepoId::from_pr_url(URL).expect("the sample URL names a repository");
    engine
        .save_pr_drafts(&PrDrafts::key(&repository, 128), &drafts)
        .expect("save the sample drafts");
}

#[cfg(not(unix))]
pub fn install(_: &Path, _: &str) {
    panic!("PERIHELION_PR needs a Unix shell for its fake CLI");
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
        "labels": if state == "empty" { json!([]) } else {
            json!([{"name": "offline", "color": "1d76db"}, {"name": "needs review", "color": "fbca04"}])
        },
        "reviewRequests": if state == "empty" { json!([]) } else {
            json!([{"__typename": "User", "login": "cat"}])
        },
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

fn repo(state: &str) -> Value {
    let commit = |oid: &str, subject: &str| {
        json!({"commit": {"oid": oid, "messageHeadline": subject,
            "committedDate": "2026-12-24T09:00:00Z",
            "authors": {"nodes": [{"name": "Ana", "user": {"login": "ana"}}]}}})
    };
    let commits = if state == "empty" {
        json!([])
    } else {
        json!([
            commit(
                "1111111111111111111111111111111111111111",
                "Queue edits locally"
            ),
            commit(HEAD, "Replay the queue on reconnect"),
        ])
    };
    let reviews = if state == "empty" {
        json!([])
    } else {
        json!([{"author": {"login": "bo"}, "state": "CHANGES_REQUESTED",
            "commit": {"oid": HEAD}}])
    };
    json!({"data": {"viewer": {"login": "ben"}, "repository": {
        "isPrivate": true,
        "mergeCommitAllowed": true,
        "squashMergeAllowed": true,
        "rebaseMergeAllowed": true,
        "autoMergeAllowed": false,
        "viewerPermission": "WRITE",
        "pullRequest": {
            "latestReviews": {"nodes": reviews},
            "commits": {"totalCount": if state == "empty" { 0 } else { 2 }, "nodes": commits},
            "head": {"nodes": []},
        },
    }}})
}

fn activity(state: &str) -> Value {
    let author = |login: &str, kind: &str| json!({"__typename": kind, "login": login});
    if state == "empty" {
        let none = json!({"pageInfo": {"hasNextPage": false, "hasPreviousPage": false},
            "nodes": []});
        return json!({"data": {"repository": {"pullRequest": {
            "reviewThreads": none, "reviews": none, "comments": none}}}});
    }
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
    let pr = |number: u64, title: &str, head: &str, author: &str, asked: &str, review: &str| {
        json!({"number": number, "title": title, "url": URL, "state": "OPEN", "isDraft": false,
            "headRefName": head, "baseRefName": "main", "headRefOid": HEAD,
            "author": {"login": author}, "reviewRequests": [{"login": asked}],
            "reviewDecision": review, "labels": [{"name": "offline", "color": "1d76db"}],
            "statusCheckRollup": [{"name": "unit tests", "status": "COMPLETED",
                "conclusion": "SUCCESS"}],
            "createdAt": "2026-12-23T08:00:00Z", "updatedAt": "2026-12-25T06:00:00Z",
            "additions": 214, "deletions": 37})
    };
    json!([
        pr(
            128,
            title(state),
            "feat/offline-sync",
            "ana",
            "ben",
            "REVIEW_REQUIRED"
        ),
        pr(
            127,
            "Export notes as CSV",
            "feat/csv-export",
            "ben",
            "cat",
            "APPROVED"
        ),
        pr(
            125,
            "Show when a note was last saved",
            "feat/saved-at",
            "dee",
            "ana",
            ""
        ),
    ])
}

fn issues() -> Value {
    let issue = |number: u64, title: &str, label: &str, color: &str| {
        json!({"number": number, "title": title, "url": URL, "body": "", "state": "OPEN",
            "author": {"login": "dee"}, "assignees": [{"login": "ana"}],
            "createdAt": "2026-12-20T08:00:00Z", "updatedAt": "2026-12-25T06:00:00Z",
            "labels": [{"name": label, "color": color}]})
    };
    json!([
        issue(
            130,
            "Notes are lost when the tab is closed offline",
            "bug",
            "d73a4a"
        ),
        issue(
            122,
            "Search should find text in titles",
            "enhancement",
            "a2eeef"
        ),
    ])
}
