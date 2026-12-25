use std::path::{Path, PathBuf};

use super::*;

const SHA: &str = "1111111111111111111111111111111111111111";

fn layer(number: u64, branch: &str, head: &str, state: LayerState) -> StackLayer {
    StackLayer {
        number,
        title: String::new(),
        branch: branch.into(),
        head: head.into(),
        state,
        draft: false,
    }
}

#[test]
fn a_stack_is_read_bottom_first_without_control_characters() {
    let stack = parse_stack(&json!({
        "number": 4,
        "base": { "ref": "main" },
        "pull_requests": [
            { "number": 1, "head": { "ref": "a", "sha": SHA }, "merged_at": "2026-01-01" },
            { "number": 2, "title": "B\u{1b}[31m\u{202e}", "draft": true,
              "head": { "ref": "b", "sha": SHA }, "state": "open" },
            { "number": 3, "head": { "ref": "c" }, "state": "closed" },
        ],
    }))
    .unwrap();
    assert_eq!((stack.number, stack.base.as_str()), (4, "main"));
    let states: Vec<_> = stack.layers.iter().map(|layer| layer.state).collect();
    assert_eq!(
        states,
        [LayerState::Merged, LayerState::Open, LayerState::Closed]
    );
    assert_eq!(stack.layers[1].title, "B[31m");
    assert_eq!(stack.position(2), Some(2));
    assert_eq!(stack.merge_layers(2).len(), 1);
    assert_eq!(stack.unmerged().len(), 2);
    // A draft is not merged, a closed layer is neither merged nor rebased.
    assert!(!stack.can_merge_through(2) && !stack.can_merge_through(9) && !stack.can_rebase());

    let flag = json!({ "number": 1, "base": "main",
        "pull_requests": [{ "number": 1, "head": { "ref": "a", "sha": "--force" } }] });
    assert!(parse_stack(&flag).is_err());
}

#[test]
fn only_the_shown_heads_are_acted_on() {
    let (a, b) = (
        layer(1, "a", SHA, LayerState::Open),
        layer(2, "b", SHA, LayerState::Open),
    );
    let now = [&a, &b];
    let seen = |one: &str, two: &str| vec![(1, one.to_owned()), (2, two.to_owned())];
    same_heads(&now, &seen(SHA, SHA), "Nothing was merged.").unwrap();
    let moved = same_heads(&now, &seen(SHA, "2222222"), "Nothing was merged.").unwrap_err();
    assert!(
        moved.to_string().contains("at PR #2") && moved.to_string().contains("Nothing was merged"),
        "{moved}"
    );
    // A layer the reader never saw, and one that is gone.
    assert!(same_heads(&now, &seen(SHA, SHA)[..1], "").is_err());
    assert!(same_heads(&now[..1], &seen(SHA, SHA), "").is_err());
}

/// A bare remote with `main`, a two-layer stack on it and one more commit on `main`.
struct Remote {
    _tmp: tempfile::TempDir,
    bare: PathBuf,
    work: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    Git::new(dir, args.iter().copied())
        .config("user.name=t")
        .config("user.email=t@example.test")
        .config("commit.gpgsign=false")
        .run()
        .unwrap()
        .text()
}

impl Remote {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (bare, work) = (tmp.path().join("remote.git"), tmp.path().join("work"));
        std::fs::create_dir(&bare).unwrap();
        std::fs::create_dir(&work).unwrap();
        git(&bare, &["init", "-q", "--bare", "-b", "main"]);
        git(&work, &["init", "-q", "-b", "main"]);
        let remote = Self {
            bare,
            work,
            _tmp: tmp,
        };
        git(&remote.work, &["remote", "add", "origin", &remote.url()]);
        remote.commit("base.txt", "base", "Initial");
        git(&remote.work, &["switch", "-qc", "a"]);
        remote.commit("a.txt", "a", "A");
        git(&remote.work, &["switch", "-qc", "b"]);
        remote.commit("b.txt", "b", "B");
        git(&remote.work, &["switch", "-q", "main"]);
        remote.commit("docs.txt", "docs", "Docs");
        git(&remote.work, &["push", "-q", "origin", "main", "a", "b"]);
        remote
    }

    fn url(&self) -> String {
        self.bare.to_str().unwrap().to_owned()
    }

    fn commit(&self, file: &str, text: &str, subject: &str) {
        std::fs::write(self.work.join(file), text).unwrap();
        git(&self.work, &["add", "-A"]);
        git(&self.work, &["commit", "-qm", subject]);
    }

    fn head(&self, branch: &str) -> String {
        git(&self.bare, &["rev-parse", &format!("refs/heads/{branch}")])
    }

    fn layers(&self) -> [StackLayer; 2] {
        [(1, "a"), (2, "b")]
            .map(|(number, branch)| layer(number, branch, &self.head(branch), LayerState::Open))
    }

    fn subjects(&self, range: &str) -> String {
        git(&self.bare, &["log", "--format=%s", range])
    }

    fn rebase(&self, layers: &[&StackLayer], merged: Option<&str>) -> Result<()> {
        cascade(&self.url(), "main", layers, merged)
    }
}

#[test]
fn each_layer_moves_onto_the_one_rebased_below_it() {
    if !crate::is_git_available() {
        return;
    }
    let remote = Remote::new();
    let [a, b] = remote.layers();
    let checkout = git(&remote.work, &["rev-parse", "a", "b", "HEAD"]);
    remote.rebase(&[&a, &b], None).unwrap();
    let (main, a, b) = (remote.head("main"), remote.head("a"), remote.head("b"));
    assert_eq!(git(&remote.bare, &["rev-parse", &format!("{a}~1")]), main);
    assert_eq!(git(&remote.bare, &["rev-parse", &format!("{b}~1")]), a);
    assert_eq!(remote.subjects(&format!("{a}..{b}")), "B");
    // The checkout is not touched.
    assert_eq!(
        git(&remote.work, &["rev-parse", "a", "b", "HEAD"]),
        checkout
    );
}

#[test]
fn a_squash_merged_layers_commits_are_left_out_of_the_one_above() {
    if !crate::is_git_available() {
        return;
    }
    let remote = Remote::new();
    let [a, b] = remote.layers();
    remote.commit("a.txt", "a", "A (#1)");
    git(&remote.work, &["push", "-q", "origin", "main"]);
    remote.rebase(&[&b], Some(&a.head)).unwrap();
    assert_eq!(remote.subjects("main..b"), "B");
    assert_eq!(remote.head("a"), a.head);
}

#[test]
fn a_branch_pushed_after_it_was_shown_is_not_overwritten() {
    if !crate::is_git_available() {
        return;
    }
    let remote = Remote::new();
    let [a, b] = remote.layers();
    git(&remote.work, &["switch", "-q", "b"]);
    remote.commit("more.txt", "more", "More");
    git(&remote.work, &["push", "-q", "origin", "b"]);
    let pushed = remote.head("b");
    let refused = remote.rebase(&[&a, &b], None).unwrap_err().to_string();
    assert!(
        refused.contains("changed at PR #2") && refused.contains("Nothing was rebased"),
        "{refused}"
    );
    assert_eq!((remote.head("a"), remote.head("b")), (a.head, pushed));
}

#[test]
fn a_conflict_stops_the_rebase_and_leaves_that_layer_as_it_was() {
    if !crate::is_git_available() {
        return;
    }
    let remote = Remote::new();
    let [a, b] = remote.layers();
    remote.commit("b.txt", "theirs", "Take b.txt");
    git(&remote.work, &["push", "-q", "origin", "main"]);
    let refused = remote.rebase(&[&a, &b], None).unwrap_err().to_string();
    assert!(
        refused.contains("PR #2 conflicts") && refused.contains("Nothing was rebased"),
        "{refused}"
    );
    assert_eq!((remote.head("a"), remote.head("b")), (a.head, b.head));
}

#[test]
fn a_commit_reverted_on_the_base_does_not_come_back_with_a_layer_that_had_merged_it() {
    if !crate::is_git_available() {
        return;
    }
    let remote = Remote::new();
    remote.commit("x.txt", "x", "X");
    git(&remote.work, &["switch", "-q", "b"]);
    git(
        &remote.work,
        &["merge", "-q", "--no-ff", "-m", "Merge main", "main"],
    );
    git(&remote.work, &["switch", "-q", "main"]);
    git(&remote.work, &["revert", "--no-edit", "HEAD"]);
    let [a, b] = remote.layers();
    remote.commit("a.txt", "a", "A (#1)");
    git(&remote.work, &["push", "-q", "origin", "main", "b"]);
    let b = layer(2, "b", &remote.head("b"), b.state);
    remote.rebase(&[&b], Some(&a.head)).unwrap();
    assert_eq!(remote.subjects("main..b"), "B");
}

#[test]
fn a_commit_picked_to_the_base_and_reverted_there_stays_in_its_layer() {
    if !crate::is_git_available() {
        return;
    }
    let remote = Remote::new();
    git(&remote.work, &["cherry-pick", "a"]);
    git(&remote.work, &["revert", "--no-edit", "HEAD"]);
    git(&remote.work, &["switch", "-q", "a"]);
    remote.commit("more.txt", "more", "More");
    git(&remote.work, &["push", "-q", "origin", "main", "a"]);
    let [a, _] = remote.layers();
    remote.rebase(&[&a], None).unwrap();
    assert_eq!(remote.subjects("main..a"), "More\nA");
}

#[test]
fn old_copies_of_a_layer_rebased_on_its_own_do_not_come_back_in_the_one_above() {
    if !crate::is_git_available() {
        return;
    }
    let remote = Remote::new();
    // Two commits on one line: put on top of the rebased ones, the first would conflict.
    git(&remote.work, &["switch", "-q", "a"]);
    remote.commit("a.txt", "a2", "A2");
    git(&remote.work, &["switch", "-q", "b"]);
    git(&remote.work, &["rebase", "-q", "a"]);
    git(&remote.work, &["switch", "-q", "a"]);
    git(&remote.work, &["rebase", "-q", "main"]);
    git(&remote.work, &["push", "-qf", "origin", "a", "b"]);
    let [a, b] = remote.layers();
    remote.rebase(&[&a, &b], None).unwrap();
    assert_eq!(remote.subjects("a..b"), "B");
    // One that the layer below has reverted since could be either, so nothing is guessed.
    git(&remote.work, &["revert", "--no-edit", "HEAD"]);
    git(&remote.work, &["push", "-qf", "origin", "a", "b"]);
    let [a, b] = remote.layers();
    let refused = remote.rebase(&[&a, &b], None).unwrap_err().to_string();
    assert!(refused.contains("PR #2 starts with"), "{refused}");
    assert_eq!((remote.head("a"), remote.head("b")), (a.head, b.head));
}

#[test]
fn a_commit_the_layer_below_took_and_undid_stays_in_the_one_above() {
    if !crate::is_git_available() {
        return;
    }
    // Never rebased: the upper layer is A, X, B and the lower A, L, X, Revert X.
    let remote = Remote::new();
    git(&remote.work, &["switch", "-qc", "x", "a"]);
    remote.commit("x.txt", "x", "X");
    git(&remote.work, &["switch", "-q", "b"]);
    git(&remote.work, &["rebase", "-q", "x"]);
    git(&remote.work, &["switch", "-q", "a"]);
    remote.commit("l.txt", "l", "L");
    git(&remote.work, &["cherry-pick", "x"]);
    git(&remote.work, &["revert", "--no-edit", "HEAD"]);
    git(&remote.work, &["push", "-qf", "origin", "a", "b"]);
    let [a, b] = remote.layers();
    remote.rebase(&[&a, &b], None).unwrap();
    assert_eq!(remote.subjects("a..b"), "B\nX");

    // Rebased on its own, and what it undid is done again above: A, Revert A, L, A, B.
    let remote = Remote::new();
    git(&remote.work, &["switch", "-q", "a"]);
    let first = git(&remote.work, &["rev-parse", "HEAD"]);
    git(&remote.work, &["revert", "--no-edit", "HEAD"]);
    remote.commit("l.txt", "l", "L");
    git(&remote.work, &["switch", "-qc", "again", "a"]);
    git(&remote.work, &["cherry-pick", &first]);
    git(&remote.work, &["switch", "-q", "b"]);
    git(&remote.work, &["rebase", "-q", "--onto", "again", &first]);
    git(&remote.work, &["switch", "-q", "a"]);
    git(&remote.work, &["rebase", "-q", "main"]);
    git(&remote.work, &["push", "-qf", "origin", "a", "b"]);
    let [a, b] = remote.layers();
    remote.rebase(&[&a, &b], None).unwrap();
    assert_eq!(remote.subjects("a..b"), "B\nA");
}

#[test]
fn a_layer_that_would_be_left_empty_stops_the_rebase_before_any_push() {
    if !crate::is_git_available() {
        return;
    }
    let remote = Remote::new();
    let [a, b] = remote.layers();
    remote.commit("b.txt", "b", "B, taken early");
    git(&remote.work, &["push", "-q", "origin", "main"]);
    let refused = remote.rebase(&[&a, &b], None).unwrap_err().to_string();
    assert!(
        refused.contains("PR #2 would be left with no commits"),
        "{refused}"
    );
    assert_eq!((remote.head("a"), remote.head("b")), (a.head, b.head));
}

/// Runs the test `name` again with a fake `gh` first on `PATH`, since `PATH` is the whole
/// process's. Only that run gets the folder: the fake answers from its files and logs calls.
#[cfg(unix)]
fn with_gh(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    const DIR: &str = "TEMPA_FAKE_STACK";
    if let Some(dir) = std::env::var_os(DIR) {
        let dir = PathBuf::from(dir);
        std::fs::write(dir.join("ran"), "").unwrap();
        return Some(dir);
    }
    let tmp = tempfile::tempdir().unwrap();
    let gh = tmp.path().join("gh");
    std::fs::write(
        &gh,
        r#"#!/bin/sh
dir="$TEMPA_FAKE_STACK"
echo "$*" >> "$dir/calls"
case "$*" in
  *"-X PUT"*merge-async*) cat >> "$dir/sent"; echo '{"status":"pending","details":{"uuid":"u-1"}}' ;;
  *merge-async/u-1*) cat "$dir/result.json" ;;
  *graphql*) cat "$dir/access.json" ;;
  *stacks?pull_request=9*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
  *stacks*) cat "$dir/stack.json" ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = std::env::var("PATH").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name])
        .env("PATH", format!("{}:{path}", tmp.path().display()))
        .env(DIR, tmp.path())
        .status()
        .unwrap();
    assert!(status.success() && tmp.path().join("ran").exists());
    None
}

#[cfg(unix)]
#[test]
fn a_stack_merge_pins_the_shown_heads_and_a_rebase_spares_protected_branches() {
    let name = "pr_stack::tests::a_stack_merge_pins_the_shown_heads_and_a_rebase_spares_protected_branches";
    let Some(dir) = with_gh(name) else { return };
    let repo = crate::repo_of_remote("https://github.com/o/r").unwrap();
    let stack = json!({ "number": 4, "base": "main", "pull_requests": [
        { "number": 1, "title": "A", "head": { "ref": "a", "sha": SHA }, "state": "open" },
        { "number": 2, "title": "B", "head": { "ref": "b", "sha": SHA }, "state": "open" },
    ] });
    // The listing answers an array, the stack's own path the object in it.
    std::fs::write(dir.join("stack.json"), json!([stack]).to_string()).unwrap();
    assert_eq!(pr_stack(&dir, &repo, 9).unwrap(), None);
    let shown = vec![(1, SHA.to_owned()), (2, SHA.to_owned())];
    let merge = |shown: &[(u64, String)]| {
        merge_stack(&dir, &repo, 2, 4, MergeMethod::Squash, shown).map_err(|e| e.to_string())
    };
    // `stacks/4` answers the same array here, which is no stack: the listing is not mistaken.
    assert!(merge(&shown).is_err());
    std::fs::write(
        dir.join("gh"),
        std::fs::read_to_string(dir.join("gh")).unwrap().replace(
            "  *stacks*) ",
            "  *stacks/4*) cat \"$dir/one.json\" ;;\n  *stacks*) ",
        ),
    )
    .unwrap();
    std::fs::write(dir.join("one.json"), stack.to_string()).unwrap();

    let stale = vec![(1, "2222222".to_owned()), (2, SHA.to_owned())];
    assert!(merge(&stale).unwrap_err().contains("at PR #1"));
    assert!(!dir.join("sent").exists());

    std::fs::write(
        dir.join("result.json"),
        r#"{"status":"failed","details":{}}"#,
    )
    .unwrap();
    assert!(merge(&shown).unwrap_err().contains("Nothing was merged"));
    std::fs::write(
        dir.join("result.json"),
        r#"{"status":"enqueued","details":{}}"#,
    )
    .unwrap();
    assert_eq!(merge(&shown), Ok(StackMerge::Queued));
    let sent = std::fs::read_to_string(dir.join("sent")).unwrap();
    assert!(
        sent.contains(&format!(r#""sha":"{SHA}""#)) && sent.contains(r#""merge_method":"squash""#),
        "{sent}"
    );

    let access = |permission: &str, rule: Value, cross: bool| {
        let pr = |branch: &str, rule: &Value| {
            json!({ "isCrossRepository": cross, "headRefName": branch,
                    "headRef": { "refUpdateRule": rule } })
        };
        let answer = json!({ "data": { "repository": {
            "viewerPermission": permission, "defaultBranchRef": { "name": "main" },
            "p1": pr("a", &Value::Null), "p2": pr("b", &rule),
        } } });
        std::fs::write(dir.join("access.json"), answer.to_string()).unwrap();
        rebase_stack(&dir, &repo, 4, &shown)
            .unwrap_err()
            .to_string()
    };
    assert!(access("READ", Value::Null, false).contains("write access"));
    assert!(access("WRITE", Value::Null, true).contains("write access"));
    assert!(access("WRITE", json!({ "pattern": "b" }), false).contains("b of PR #2 is protected"));
}
