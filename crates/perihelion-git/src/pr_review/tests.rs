use super::*;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn repo(url: &str) -> RepoId {
    RepoId::from_pr_url(url).unwrap()
}

fn github() -> RepoId {
    repo("https://github.com/o/r/pull/5")
}

fn gitlab() -> RepoId {
    repo("https://gitlab.example.org/g/sub/r/-/merge_requests/5")
}

/// Old lines 1-4 and new lines 1-4: context, a replaced line, context, and a second hunk.
fn hunks() -> Vec<Hunk> {
    parse_patch(
        "diff --git a/n.rs b/n.rs\nrename from o.rs\nrename to n.rs\n--- a/o.rs\n+++ b/n.rs\n\
         @@ -1,3 +1,3 @@\n one\n-two\n+2\n three\n@@ -9,1 +9,2 @@\n nine\n+ten\n",
    )
    .remove(0)
    .hunks
}

fn draft(start: (bool, u32), end: (bool, u32), path: &str) -> DraftComment {
    DraftComment {
        path: path.into(),
        old_path: Some("o.rs".into()),
        body: "-F body=@/etc/passwd".into(),
        ..line_draft(&hunks(), start, end).unwrap()
    }
}

fn review(comments: Vec<DraftComment>) -> ReviewSubmission {
    ReviewSubmission {
        verdict: Verdict::RequestChanges,
        body: "--summary".into(),
        comments,
        head: SHA.into(),
    }
}

fn sent(call: &CliCall) -> (String, Value) {
    let (args, stdin) = call.parts();
    (args, serde_json::from_str(stdin.unwrap()).unwrap())
}

#[test]
fn lines_are_found_on_their_side_and_a_range_stays_in_one_hunk() {
    let added = draft((false, 2), (false, 2), "n.rs");
    assert_eq!(
        (
            added.line,
            added.old_side,
            added.start_line,
            added.other_line
        ),
        (2, false, None, None)
    );
    let removed = draft((true, 2), (true, 2), "n.rs");
    assert_eq!((removed.line, removed.old_side), (2, true));
    // An unchanged line has a number in both versions.
    assert_eq!(draft((false, 3), (false, 3), "n.rs").other_line, Some(3));
    // Picked upwards, from a removed line to the context above it.
    let range = draft((true, 2), (false, 1), "n.rs");
    assert_eq!(
        (range.line, range.old_side, range.start_line),
        (2, true, Some(1))
    );
    assert_eq!(range.place(), "n.rs:1-2");
    assert!(line_draft(&hunks(), (false, 3), (false, 10)).is_none());
    assert!(line_draft(&hunks(), (false, 99), (false, 99)).is_none());
}

#[test]
fn a_github_review_is_one_request_with_text_on_stdin() {
    let range = draft((false, 1), (false, 3), "n.rs");
    let old = draft((true, 2), (true, 2), "n.rs");
    let (args, body) = sent(&github_review(&github(), 5, &review(vec![range, old])));
    assert_eq!(
        args,
        "gh api --hostname github.com -X POST repos/o/r/pulls/5/reviews --input -"
    );
    assert_eq!(body["commit_id"], SHA);
    assert_eq!(body["event"], "REQUEST_CHANGES");
    assert_eq!(body["body"], "--summary");
    assert_eq!(
        body["comments"][0],
        json!({"path": "n.rs", "line": 3, "side": "RIGHT", "start_line": 1,
               "start_side": "RIGHT", "body": "-F body=@/etc/passwd"})
    );
    assert_eq!(
        body["comments"][1],
        json!({"path": "n.rs", "line": 2, "side": "LEFT", "body": "-F body=@/etc/passwd"})
    );
}

#[test]
fn a_gitlab_position_names_both_paths_and_the_commits_it_was_written_on() {
    let refs = json!({"base_sha": "b", "start_sha": "s", "head_sha": "h"});
    let position = |comment: &DraftComment| {
        let (args, body) = sent(&gitlab_discussion(&gitlab(), 5, comment, &refs));
        assert!(args.ends_with(
            "-X POST projects/g%2Fsub%2Fr/merge_requests/5/discussions --input - \
             -H Content-Type: application/json"
        ));
        body
    };
    // A renamed file keeps its old name beside the new one.
    let context = position(&draft((false, 3), (false, 3), "n.rs"));
    assert_eq!(context["position"]["old_path"], "o.rs");
    assert_eq!(context["position"]["new_path"], "n.rs");
    assert_eq!(context["position"]["new_line"], 3);
    assert_eq!(context["position"]["old_line"], 3);
    assert_eq!(context["position"]["head_sha"], "h");
    let removed = position(&draft((true, 2), (true, 2), "n.rs"));
    assert_eq!(removed["position"]["old_line"], 2);
    assert!(removed["position"].get("new_line").is_none());
    let range = position(&draft((false, 1), (false, 3), "n.rs"));
    assert_eq!(range["body"], "Lines 1 to 3:\n\n-F body=@/etc/passwd");
}

#[test]
fn a_reply_goes_to_one_thread_with_its_text_on_stdin() {
    let (args, body) = sent(&reply_command(&github(), 5, "PRRT_a=", "@me -F").unwrap());
    assert!(args.ends_with("-X POST graphql --input -"));
    assert_eq!(
        body["variables"],
        json!({"id": "PRRT_a=", "body": "@me -F"})
    );
    let (args, body) = sent(&reply_command(&gitlab(), 5, "abc123", "hi").unwrap());
    assert!(args.contains("discussions/abc123/notes "));
    assert_eq!(body, json!({"body": "hi"}));
    assert!(reply_command(&github(), 5, "a/../b", "hi").is_err());
    assert!(reply_command(&github(), 5, "a", "  ").is_err());
}

#[test]
fn an_empty_review_is_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let empty = ReviewSubmission {
        verdict: Verdict::Comment,
        body: " ".into(),
        comments: Vec::new(),
        head: SHA.into(),
    };
    assert!(submit_review(dir.path(), &github(), 5, &empty, &mut |_| {}).is_err());
}

/// A comment follows its lines only where they are found once, near where they were.
#[test]
fn a_comment_moves_to_the_same_lines_of_a_newer_diff() {
    let patch = |lines: &str, start: u32| {
        format!(
            "diff --git a/n.rs b/n.rs\n--- a/n.rs\n+++ b/n.rs\n@@ -1,1 +{start},{} @@\n{lines}",
            lines.lines().filter(|l| !l.starts_with('-')).count()
        )
    };
    let was = patch(" one\n+let a = 1;\n+let b = 2;\n", 1);
    let hunks = parse_patch(&was).remove(0).hunks;
    let draft = |start, end| DraftComment {
        id: 4,
        path: "n.rs".into(),
        body: "Why?".into(),
        head: "old".into(),
        ..line_draft(&hunks, (false, start), (false, end)).unwrap()
    };
    let (one, range) = (draft(2, 2), draft(2, 3));
    let moved = |lines: &str, start, draft: &DraftComment| {
        moved_drafts(&patch(lines, start), std::slice::from_ref(draft), "new").pop()
    };
    let at = moved("+zero\n one\n+let a = 1;\n+let b = 2;\n", 1, &one).unwrap();
    assert_eq!((at.id, at.line, at.head.as_str()), (4, 3, "new"));
    assert_eq!(at.moved_note().as_deref(), Some("Moved from line 2 to 3"));
    assert_eq!(at.body, "Why?");
    let at = moved(" one\n+let a = 1;\n+let b = 2;\n", 11, &range).unwrap();
    assert_eq!((at.start_line, at.line), (Some(12), 13));
    // Twice, far away, changed, no longer added, between other rows, and gone.
    for (lines, start) in [
        (" one\n+zero\n+let a = 1;\n+let b = 2;\n", 1),
        (" one\n+let a = 1;\n+let a = 1;\n+let b = 2;\n", 1),
        (" one\n+let a = 1;\n+let b = 2;\n", 200),
        (" one\n+let a = 3;\n+let b = 2;\n", 1),
        (" one\n let a = 1;\n+let b = 2;\n", 1),
        (" one\n+two\n", 1),
    ] {
        assert_eq!(moved(lines, start, &one), None, "{lines}");
    }
    // A comment saved without its lines cannot be placed.
    let bare = DraftComment {
        quoted: Vec::new(),
        ..one
    };
    assert_eq!(moved(" one\n+let a = 1;\n", 1, &bare), None);
}

/// One file with lines added after its first ones, from line `start` on, as a diff.
fn added(lines: &str, start: u32) -> String {
    format!(
        "diff --git a/n.rs b/n.rs\n--- a/n.rs\n+++ b/n.rs\n@@ -1,1 +{start},{} @@\n{lines}",
        lines.lines().count()
    )
}

/// What is left of a comment on new line `line` of `was` in the diff `now`.
fn follow(was: &str, line: u32, now: &str) -> Option<DraftComment> {
    let hunks = parse_patch(was).remove(0).hunks;
    let draft = DraftComment {
        path: "n.rs".into(),
        ..line_draft(&hunks, (false, line), (false, line)).unwrap()
    };
    moved_drafts(now, &[draft], "new").pop()
}

/// The `}` of a removed function leaves one `}` behind, and it is another one.
#[test]
fn a_comment_on_a_repeated_line_stays_behind() {
    let was = added(" top\n+fn a() {\n+one();\n+}\n+fn b() {\n+two();\n+}\n", 1);
    let now = added(" top\n+fn b() {\n+two();\n+}\n", 1);
    assert_eq!(follow(&was, 4, &now), None);
    let was = added(" top\n+return None;\n+x();\n+return None;\n", 1);
    let now = added(" top\n+return None;\n+x();\n", 1);
    assert_eq!(follow(&was, 2, &now), None);
}

#[test]
fn a_unique_line_moves_only_between_the_same_neighbours() {
    let was = added(" top\n+let a = 1;\n+\n+end();\n", 1);
    let moved = follow(&was, 2, &added(" top\n+let a = 1;\n+\n+end();\n", 11)).unwrap();
    assert_eq!(moved.line, 12);
    for now in [
        " other\n+let a = 1;\n+\n+end();\n",
        " top\n+let a = 1;\n+\n+stop();\n",
        "+let a = 1;\n+\n+end();\n",
    ] {
        assert_eq!(follow(&was, 2, &added(now, 1)), None, "{now}");
    }
    // Nothing around it to tell it by.
    let lone = added("+let a = 1;\n", 1);
    assert_eq!(follow(&lone, 1, &lone), None);
}

/// Two functions with the same body, and the guard one of them gained. The diff shows three rows
/// around it, none of which says whose they are.
#[test]
fn a_comment_does_not_go_to_the_same_lines_of_another_function() {
    let patch = |old: u32, new: u32| {
        let lines = " load();\n log();\n run();\n+if x { return None; }\n save();\n close();\n }\n";
        format!(
            "diff --git a/n.rs b/n.rs\n--- a/n.rs\n+++ b/n.rs\n@@ -{old},6 +{new},7 @@\n{lines}"
        )
    };
    // Something was added above: the same place of the old version.
    let moved = follow(&patch(2, 2), 5, &patch(2, 9)).unwrap();
    assert_eq!(
        moved.moved_note().as_deref(),
        Some("Moved from line 5 to 12")
    );
    // The guard moved to the function below, with and without the first one deleted.
    for new in [12, 2] {
        assert_eq!(follow(&patch(2, 2), 5, &patch(12, new)), None);
        // Nor does a comment on an unchanged line beside it.
        assert_eq!(follow(&patch(2, 2), 3, &patch(12, new)), None);
    }
}

/// The same guard in another function, on the very line the comment was on.
#[test]
fn a_comment_does_not_go_to_a_look_alike_in_another_function() {
    let guard = "+    if x {\n+        return None;\n+    }\n";
    let was = added(&format!(" top\n fn a() {{\n{guard} }}\n"), 9);
    let now = added(&format!(" top\n fn b() {{\n{guard} }}\n"), 9);
    assert_eq!(follow(&was, 12, &was).unwrap().line, 12);
    assert_eq!(follow(&was, 12, &now), None);
}

/// Blank rows as far as the kept ones reach say nothing about what is above them.
#[test]
fn a_comment_between_blank_rows_stays_behind() {
    let blanks = "+\n".repeat(CONTEXT);
    let was = added(&format!("+first();\n{blanks}+x = 1;\n+end();\n"), 1);
    let now = added(&format!("+other();\n{blanks}+x = 1;\n+end();\n"), 1);
    assert_eq!(follow(&was, 12, &now), None);
}

/// One commit puts the removed guard of `a` back and removes that of `b`.
#[test]
fn a_comment_on_a_removed_line_never_goes_to_another_number() {
    let patch = |start: u32| {
        let lines = " x\n-if x {\n-    return None;\n-}\n y\n";
        format!(
            "diff --git a/n.rs b/n.rs\n--- a/n.rs\n+++ b/n.rs\n@@ -{start},5 +{start},2 @@\n{lines}"
        )
    };
    let hunks = parse_patch(&patch(10)).remove(0).hunks;
    let draft = DraftComment {
        path: "n.rs".into(),
        ..line_draft(&hunks, (true, 12), (true, 12)).unwrap()
    };
    let moved = |start| moved_drafts(&patch(start), std::slice::from_ref(&draft), "new").pop();
    assert_eq!(moved(10).unwrap().line, 12);
    assert_eq!(moved(30), None);
}
