mod common;

use perihelion_git::{
    ChangeKind, DiffLineKind, DiffRange, Error, FileChange, branch_commits, commit_all,
    commit_diff, diff_all, diff_between, diff_file, diff_range, head_text, parse_patch,
    revert_hunk, status,
};

fn find<'a>(changes: &'a [FileChange], path: &str) -> &'a FileChange {
    changes
        .iter()
        .find(|c| c.path == path)
        .unwrap_or_else(|| panic!("{path} not in {changes:#?}"))
}

fn numbered(prefix: &str, n: usize) -> String {
    (1..=n).map(|i| format!("{prefix}{i}\n")).collect()
}

#[test]
fn status_reports_every_kind_with_counts() {
    let t = repo!(committed);
    t.write("mod.txt", "a\nb\nc\n");
    t.write("del.txt", "x\ny\n");
    t.write("ren_old.txt", &numbered("line ", 10));
    t.commit_all("base");

    t.write("mod.txt", "a\nB\nc\nd\n"); // +2 -1
    std::fs::remove_file(t.path("del.txt")).unwrap(); // -2
    std::fs::remove_file(t.path("ren_old.txt")).unwrap();
    t.write("ren_new.txt", &numbered("line ", 10)); // pure rename, not staged
    t.write("added.txt", "one\ntwo\n");
    t.git(&["add", "added.txt"]);
    t.write("untracked.txt", "1\n2\n3\n4\n"); // +4
    t.write("ignored.log", "noise\n");
    t.write_bytes("blob.bin", &[0, 1, 2, 3, 0, 255, 0, 7]);

    let changes = status(&t.root).unwrap();
    let paths: Vec<_> = changes.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "added.txt",
            "blob.bin",
            "del.txt",
            "mod.txt",
            "ren_new.txt",
            "untracked.txt"
        ],
        "ignored files must not appear, output must be sorted"
    );

    let m = find(&changes, "mod.txt");
    assert_eq!(
        (m.kind, m.additions, m.deletions, m.binary),
        (ChangeKind::Modified, 2, 1, false)
    );
    let d = find(&changes, "del.txt");
    assert_eq!(
        (d.kind, d.additions, d.deletions),
        (ChangeKind::Deleted, 0, 2)
    );
    let r = find(&changes, "ren_new.txt");
    assert_eq!(r.kind, ChangeKind::Renamed);
    assert_eq!(r.old_path.as_deref(), Some("ren_old.txt"));
    assert_eq!((r.additions, r.deletions), (0, 0));
    let a = find(&changes, "added.txt");
    assert_eq!(
        (a.kind, a.additions, a.deletions),
        (ChangeKind::Added, 2, 0)
    );
    let u = find(&changes, "untracked.txt");
    assert_eq!(
        (u.kind, u.additions, u.deletions, u.old_path.clone()),
        (ChangeKind::Untracked, 4, 0, None)
    );
    let b = find(&changes, "blob.bin");
    assert_eq!(
        (b.kind, b.binary, b.additions, b.deletions),
        (ChangeKind::Untracked, true, 0, 0)
    );
}

#[test]
fn status_is_empty_for_a_clean_tree_and_works_from_subdirectories() {
    let t = repo!(committed);
    assert!(status(&t.root).unwrap().is_empty());
    t.write("sub/dir/f.txt", "f\n");
    let from_sub = status(&t.path("sub/dir")).unwrap();
    assert_eq!(from_sub.len(), 1);
    assert_eq!(from_sub[0].path, "sub/dir/f.txt");
}

#[test]
fn status_handles_spaces_and_non_ascii_paths() {
    let t = repo!(committed);
    t.write("dir with space/my file.txt", "a\nb\n");
    t.write("café/naïve résumé.txt", "x\n");
    t.write("日本語/ファイル.md", "1\n2\n3\n");
    t.write("tab\there.txt", "t\n");
    let changes = status(&t.root).unwrap();
    assert_eq!(find(&changes, "dir with space/my file.txt").additions, 2);
    assert_eq!(find(&changes, "café/naïve résumé.txt").additions, 1);
    assert_eq!(find(&changes, "日本語/ファイル.md").additions, 3);
    assert_eq!(find(&changes, "tab\there.txt").additions, 1);
    assert!(changes.iter().all(|c| c.kind == ChangeKind::Untracked));

    // Committed non-ASCII files report modifications and deletions with the right names.
    t.commit_all("unicode");
    t.write("日本語/ファイル.md", "1\n2\n");
    std::fs::remove_file(t.path("café/naïve résumé.txt")).unwrap();
    let changes = status(&t.root).unwrap();
    assert_eq!(
        find(&changes, "日本語/ファイル.md").kind,
        ChangeKind::Modified
    );
    assert_eq!(
        find(&changes, "café/naïve résumé.txt").kind,
        ChangeKind::Deleted
    );
}

#[test]
fn status_on_a_repository_without_commits() {
    let t = repo!();
    t.write("first.txt", "1\n2\n");
    t.write("staged.txt", "s\n");
    t.git(&["add", "staged.txt"]);
    let changes = status(&t.root).unwrap();
    assert_eq!(find(&changes, "first.txt").kind, ChangeKind::Untracked);
    assert_eq!(find(&changes, "first.txt").additions, 2);
    assert_eq!(find(&changes, "staged.txt").kind, ChangeKind::Added);
}

#[test]
fn status_does_not_touch_the_index() {
    let t = repo!(committed);
    t.write("staged.txt", "s\n");
    t.git(&["add", "staged.txt"]);
    t.write("README.md", "changed\n");
    let before = std::fs::read(t.path(".git/index")).unwrap();
    let porcelain = t.git(&["status", "--porcelain"]);
    status(&t.root).unwrap();
    diff_all(&t.root).unwrap();
    diff_file(&t.root, "README.md").unwrap();
    assert_eq!(std::fs::read(t.path(".git/index")).unwrap(), before);
    assert_eq!(t.git(&["status", "--porcelain"]), porcelain);
    let leftovers: Vec<_> = std::fs::read_dir(t.path(".git"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("perihelion-index")
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "temporary index files must be cleaned up"
    );
}

#[test]
fn diff_file_covers_modified_untracked_deleted_and_unchanged() {
    let t = repo!(committed);
    t.write("mod.txt", "a\nb\nc\n");
    t.write("del.txt", "x\ny\n");
    t.commit_all("base");

    t.write("mod.txt", "a\nB\nc\n");
    std::fs::remove_file(t.path("del.txt")).unwrap();
    t.write("new dir/ünï cöde.txt", "n1\nn2\n");

    let modified = diff_file(&t.root, "mod.txt").unwrap();
    assert!(
        modified.starts_with("diff --git a/mod.txt b/mod.txt\n"),
        "{modified}"
    );
    assert!(
        modified.contains("\n-b\n") && modified.contains("\n+B\n"),
        "{modified}"
    );

    let deleted = diff_file(&t.root, "del.txt").unwrap();
    assert!(deleted.contains("deleted file mode"), "{deleted}");
    assert!(
        deleted.contains("+++ /dev/null") && deleted.contains("\n-x\n-y\n"),
        "{deleted}"
    );

    let untracked = diff_file(&t.root, "new dir/ünï cöde.txt").unwrap();
    assert!(untracked.contains("new file mode"), "{untracked}");
    assert!(untracked.contains("--- /dev/null"), "{untracked}");
    assert!(
        untracked.contains("+++ b/new dir/ünï cöde.txt"),
        "{untracked}"
    );
    assert!(untracked.contains("\n+n1\n+n2\n"), "{untracked}");

    assert_eq!(diff_file(&t.root, "README.md").unwrap(), "");
    // Absolute paths inside the work tree are accepted.
    let abs = t.path("mod.txt");
    assert_eq!(diff_file(&t.root, abs.to_str().unwrap()).unwrap(), modified);
    assert!(matches!(
        diff_file(&t.root, ""),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn diff_file_treats_glob_characters_literally() {
    let t = repo!(committed);
    t.write("a[1].txt", "bracket\n");
    t.write("a1.txt", "plain\n");
    let patch = diff_file(&t.root, "a[1].txt").unwrap();
    assert!(
        patch.contains("+bracket") && !patch.contains("+plain"),
        "{patch}"
    );
}

#[test]
fn head_text_reads_the_committed_version() {
    let t = repo!(committed);
    t.write("src/ünï.txt", "one\ntwo\n");
    t.commit_all("base");
    t.write("src/ünï.txt", "one\nTWO\n");
    t.write("new.txt", "fresh\n");

    assert_eq!(
        head_text(&t.root, "src/ünï.txt").unwrap().as_deref(),
        Some("one\ntwo\n")
    );
    assert_eq!(
        head_text(&t.root, &t.path("src/ünï.txt").to_string_lossy())
            .unwrap()
            .as_deref(),
        Some("one\ntwo\n")
    );
    assert_eq!(head_text(&t.root, "new.txt").unwrap(), None);
    assert_eq!(head_text(&t.root, "src").unwrap(), None);
    assert!(head_text(&t.root, "").is_err());
}

#[test]
fn head_text_is_none_without_commits() {
    let t = repo!();
    t.write("first.txt", "1\n");
    assert_eq!(head_text(&t.root, "first.txt").unwrap(), None);
}

#[test]
fn diff_all_shows_renames_and_everything_else() {
    let t = repo!(committed);
    t.write("old.txt", &numbered("l", 12));
    t.commit_all("base");
    std::fs::remove_file(t.path("old.txt")).unwrap();
    t.write("new.txt", &numbered("l", 12));
    t.write("extra.txt", "e\n");
    let patch = diff_all(&t.root).unwrap();
    assert!(
        patch.contains("rename from old.txt") && patch.contains("rename to new.txt"),
        "{patch}"
    );
    assert!(
        patch.contains("diff --git a/extra.txt b/extra.txt"),
        "{patch}"
    );
    let files = parse_patch(&patch);
    assert_eq!(files.len(), 2);
    let renamed = files.iter().find(|f| f.path == "new.txt").unwrap();
    assert_eq!(renamed.old_path.as_deref(), Some("old.txt"));
}

#[test]
fn diff_between_refs() {
    let t = repo!(committed);
    let first = t.git(&["rev-parse", "HEAD"]);
    t.write("README.md", "hello\nworld\n");
    let second = t.commit_all("second");
    let patch = diff_between(&t.root, &first, &second).unwrap();
    assert!(patch.contains("+world"), "{patch}");
    assert_eq!(diff_between(&t.root, &first, &first).unwrap(), "");
    assert!(matches!(
        diff_between(&t.root, "--output=x", "HEAD"),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        diff_between(&t.root, "no-such-ref", "HEAD"),
        Err(Error::Git { .. })
    ));
}

fn two_hunk_setup() -> Option<common::TestRepo> {
    let t = common::init_with_commit()?;
    t.write("big.txt", &numbered("line ", 40));
    t.commit_all("big");
    let mut content = numbered("line ", 40);
    content = content
        .replace("line 3\n", "LINE THREE\n")
        .replace("line 35\n", "LINE THIRTY-FIVE\n");
    t.write("big.txt", &content);
    Some(t)
}

#[test]
fn parse_patch_on_a_real_multi_hunk_diff() {
    let Some(t) = two_hunk_setup() else { return };
    let patch = diff_file(&t.root, "big.txt").unwrap();
    let files = parse_patch(&patch);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "big.txt");
    let hunks = &files[0].hunks;
    assert_eq!(hunks.len(), 2);
    assert_eq!(
        (
            hunks[0].old_start,
            hunks[0].old_lines,
            hunks[0].new_start,
            hunks[0].new_lines
        ),
        (1, 6, 1, 6)
    );
    assert_eq!((hunks[1].old_start, hunks[1].old_lines), (32, 7));

    let removed: Vec<_> = hunks[0]
        .lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Remove)
        .collect();
    let added: Vec<_> = hunks[0]
        .lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Add)
        .collect();
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].text, "line 3");
    assert_eq!(added[0].text, "LINE THREE");

    // Rebuilding the text from the parsed hunks reproduces the patch body exactly.
    let mut rebuilt = String::new();
    for h in hunks {
        rebuilt.push_str(&h.header);
        rebuilt.push('\n');
        for l in &h.lines {
            rebuilt.push(match l.kind {
                DiffLineKind::Context => ' ',
                DiffLineKind::Add => '+',
                DiffLineKind::Remove => '-',
            });
            rebuilt.push_str(&l.text);
            rebuilt.push('\n');
        }
    }
    let body_start = patch.find("@@ ").unwrap();
    assert_eq!(rebuilt, &patch[body_start..]);
}

#[test]
fn revert_hunk_reverts_only_the_chosen_hunk() {
    let Some(t) = two_hunk_setup() else { return };
    revert_hunk(&t.root, "big.txt", 0, None).unwrap();
    let content = t.read("big.txt");
    assert!(
        content.contains("\nline 3\n"),
        "first hunk must be reverted"
    );
    assert!(!content.contains("LINE THREE"));
    assert!(
        content.contains("LINE THIRTY-FIVE"),
        "second hunk must stay"
    );

    let remaining = parse_patch(&diff_file(&t.root, "big.txt").unwrap());
    assert_eq!(remaining[0].hunks.len(), 1);

    assert!(matches!(
        revert_hunk(&t.root, "big.txt", 1, None),
        Err(Error::HunkNotFound { index: 1, .. })
    ));
    revert_hunk(&t.root, "big.txt", 0, None).unwrap();
    assert_eq!(t.read("big.txt"), numbered("line ", 40));
    assert!(matches!(
        revert_hunk(&t.root, "big.txt", 0, None),
        Err(Error::HunkNotFound { .. })
    ));
}

#[test]
fn revert_hunk_leaves_a_hunk_that_was_not_seen_alone() {
    let Some(t) = two_hunk_setup() else { return };
    let hunks = |path: &str| {
        parse_patch(&diff_file(&t.root, path).unwrap())[0]
            .hunks
            .clone()
    };
    let seen = hunks("big.txt");
    revert_hunk(&t.root, "big.txt", 0, Some(&seen[0])).unwrap();
    // The second hunk is the first one now, so the number seen before no longer fits.
    let before = t.read("big.txt");
    assert!(matches!(
        revert_hunk(&t.root, "big.txt", 0, Some(&seen[0])),
        Err(Error::HunkNotFound { .. })
    ));
    assert_eq!(t.read("big.txt"), before);
    // A renamed file is one new file by its path: taking that back would delete it.
    std::fs::rename(t.root.join("big.txt"), t.root.join("moved.txt")).unwrap();
    assert!(matches!(
        revert_hunk(&t.root, "moved.txt", 0, Some(&seen[1])),
        Err(Error::HunkNotFound { .. })
    ));
    assert_eq!(t.read("moved.txt"), before);
    std::fs::rename(t.root.join("moved.txt"), t.root.join("big.txt")).unwrap();
    // Other text on the same lines was never on screen.
    let seen = hunks("big.txt");
    let added = &seen[0].lines.iter().find(|l| l.kind == DiffLineKind::Add);
    let retyped = before.replace(&added.unwrap().text, "typed since");
    t.write("big.txt", &retyped);
    assert_eq!(hunks("big.txt")[0].header, seen[0].header);
    assert!(matches!(
        revert_hunk(&t.root, "big.txt", 0, Some(&seen[0])),
        Err(Error::HunkNotFound { .. })
    ));
    assert_eq!(t.read("big.txt"), retyped);
}

#[test]
fn revert_hunk_sees_the_last_line_break_and_bytes_that_are_not_utf_8() {
    let Some(t) = two_hunk_setup() else { return };
    // Only the last line break went after the diff was read.
    t.write("end.txt", "one\ntwo\n");
    commit_all(&t.root, "end").unwrap();
    t.write("end.txt", "one\nchanged\n");
    let seen = parse_patch(&diff_file(&t.root, "end.txt").unwrap())[0].hunks[0].clone();
    t.write("end.txt", "one\nchanged");
    assert!(matches!(
        revert_hunk(&t.root, "end.txt", 0, Some(&seen)),
        Err(Error::HunkNotFound { .. })
    ));
    assert_eq!(t.read("end.txt"), "one\nchanged");
    // A Latin-1 line comes back byte for byte.
    let file = t.root.join("latin.txt");
    std::fs::write(&file, b"caf\xe9\n").unwrap();
    commit_all(&t.root, "latin").unwrap();
    std::fs::write(&file, "tea\n").unwrap();
    let seen = |path| parse_patch(&diff_file(&t.root, path).unwrap())[0].hunks[0].clone();
    revert_hunk(&t.root, "latin.txt", 0, Some(&seen("latin.txt"))).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"caf\xe9\n");
    // Two Latin-1 letters read alike, so an added one is never thrown away.
    std::fs::write(&file, b"th\xe9\n").unwrap();
    let before = seen("latin.txt");
    std::fs::write(&file, b"th\xe8\n").unwrap();
    assert!(matches!(
        revert_hunk(&t.root, "latin.txt", 0, Some(&before)),
        Err(Error::HunkNotUtf8)
    ));
    assert_eq!(std::fs::read(&file).unwrap(), b"th\xe8\n");
    // Nor the mark an editor saved in its place.
    std::fs::write(&file, "th\u{FFFD}\n").unwrap();
    assert!(matches!(
        revert_hunk(&t.root, "latin.txt", 0, Some(&before)),
        Err(Error::HunkNotUtf8)
    ));
    assert_eq!(std::fs::read(&file).unwrap(), "th\u{FFFD}\n".as_bytes());
}

#[test]
fn revert_hunk_picks_the_second_hunk_and_leaves_the_index_alone() {
    let Some(t) = two_hunk_setup() else { return };
    t.git(&["add", "README.md"]);
    let before = std::fs::read(t.path(".git/index")).unwrap();
    revert_hunk(&t.root, "big.txt", 1, None).unwrap();
    let content = t.read("big.txt");
    assert!(content.contains("LINE THREE") && content.contains("\nline 35\n"));
    assert_eq!(std::fs::read(t.path(".git/index")).unwrap(), before);
}

#[test]
fn revert_hunk_handles_missing_trailing_newline_and_special_names() {
    let t = repo!(committed);
    t.write("odd name é.txt", "a\nb");
    t.commit_all("no newline");
    t.write("odd name é.txt", "a\nc");
    revert_hunk(&t.root, "odd name é.txt", 0, None).unwrap();
    assert_eq!(t.read("odd name é.txt"), "a\nb");
}

#[test]
fn revert_hunk_restores_deleted_and_removes_untracked_files() {
    let t = repo!(committed);
    t.write("keep.txt", "k1\nk2\n");
    t.commit_all("keep");
    std::fs::remove_file(t.path("keep.txt")).unwrap();
    revert_hunk(&t.root, "keep.txt", 0, None).unwrap();
    assert_eq!(t.read("keep.txt"), "k1\nk2\n");

    t.write("scratch.txt", "s1\ns2\n");
    revert_hunk(&t.root, "scratch.txt", 0, None).unwrap();
    assert!(
        !t.exists("scratch.txt"),
        "reverting a whole new file removes it"
    );
}

#[test]
fn commit_all_commits_everything_and_reports_the_sha() {
    let t = repo!(committed);
    t.write("a.txt", "a\n");
    t.write("sub/b.txt", "b\n");
    std::fs::remove_file(t.path("README.md")).unwrap();
    t.write("noise.log", "ignored\n");

    let sha = commit_all(&t.root, "add things\n\nbody line").unwrap();
    assert_eq!(sha, t.git(&["rev-parse", "HEAD"]));
    assert_eq!(
        t.git(&["log", "-1", "--format=%B"]),
        "add things\n\nbody line"
    );
    let files = t.git(&["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(files.contains("a.txt") && files.contains("sub/b.txt"));
    assert!(!files.contains("README.md") && !files.contains("noise.log"));
    assert_eq!(t.git(&["status", "--porcelain"]), "");

    assert!(matches!(
        commit_all(&t.root, "again"),
        Err(Error::NothingToCommit)
    ));
    t.write("c.txt", "c\n");
    assert!(matches!(
        commit_all(&t.root, "   "),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn commit_all_creates_the_first_commit() {
    let t = repo!();
    t.write("first.txt", "1\n");
    let sha = commit_all(&t.root, "root commit").unwrap();
    assert_eq!(sha.len(), 40);
    assert_eq!(t.git(&["rev-list", "--count", "HEAD"]), "1");
    assert!(matches!(
        commit_all(&t.root, "empty"),
        Err(Error::NothingToCommit)
    ));
}

#[test]
fn branch_diff_covers_commits_and_uncommitted_work_since_the_base() {
    let t = repo!(committed);
    // On the default branch there is nothing to measure against.
    assert_eq!(perihelion_git::branch_base(&t.root).unwrap(), None);

    t.git(&["checkout", "-q", "-b", "feature"]);
    assert_eq!(
        perihelion_git::branch_base(&t.root).unwrap().as_deref(),
        Some("main")
    );
    t.write("committed.txt", "on the branch\n");
    t.commit_all("branch work");

    // The default branch moving on doesn't show up in the branch's diff.
    t.git(&["checkout", "-q", "main"]);
    t.write("upstream.txt", "only on main\n");
    t.commit_all("main work");
    t.git(&["checkout", "-q", "feature"]);
    t.write("loose.txt", "not committed\n");

    let patch = perihelion_git::diff_since_branch_base(&t.root, "main").unwrap();
    assert!(patch.contains("+++ b/committed.txt"), "{patch}");
    assert!(patch.contains("+++ b/loose.txt"), "{patch}");
    assert!(!patch.contains("upstream.txt"), "{patch}");

    assert!(perihelion_git::diff_since_branch_base(&t.root, "-x").is_err());
    t.git(&["checkout", "-q", "--detach"]);
    assert_eq!(perihelion_git::branch_base(&t.root).unwrap(), None);
}

#[test]
fn lists_branch_commits_and_diffs_each_one() {
    let t = repo!(committed);
    t.git(&["checkout", "-q", "-b", "feature"]);
    t.write("a.txt", "one\n");
    let first = t.commit_all("add a");
    t.write("a.txt", "two\n");
    let second = t.commit_all("change a");

    let (commits, truncated) = branch_commits(&t.root).unwrap();
    assert!(!truncated);
    let ids: Vec<_> = commits.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, [second.as_str(), first.as_str()]);
    assert_eq!(commits[0].subject, "change a");
    assert!(commits[0].committed_at_ms > 0);

    let patch = commit_diff(&t.root, &second).unwrap();
    assert!(patch.contains("-one\n+two\n"), "{patch}");
    assert!(
        commit_diff(&t.root, &first)
            .unwrap()
            .contains("new file mode")
    );

    // The root commit is compared with an empty tree.
    let root = t.git(&["rev-list", "--max-parents=0", "HEAD"]);
    assert!(commit_diff(&t.root, &root).unwrap().contains("+hello"));
    assert!(matches!(
        commit_diff(&t.root, "--output=x"),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn hiding_whitespace_leaves_out_indent_only_edits() {
    let t = repo!(committed);
    t.write("a.txt", "one\ntwo\n");
    t.write("b.txt", "keep\n");
    t.commit_all("base");
    t.write("a.txt", "    one\ntwo\n");
    t.write("b.txt", "kept\n");

    let full = diff_range(&t.root, DiffRange::Uncommitted, false).unwrap();
    assert!(full.contains("+    one"), "{full}");
    let hidden = diff_range(&t.root, DiffRange::Uncommitted, true).unwrap();
    assert!(!hidden.contains("+    one"), "{hidden}");
    assert!(hidden.contains("+kept"), "{hidden}");
    assert_eq!(diff_all(&t.root).unwrap(), full);
}
