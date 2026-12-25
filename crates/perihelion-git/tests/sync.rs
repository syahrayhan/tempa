//! Merging the base branch into a feature branch.

mod common;

use perihelion_git::{
    BaseMerge, Error, conflicted_files, files_with_conflict_markers, finish_merge, merge_base_in,
    merge_in_progress,
};

/// A repository on `feature`, branched from `main`, where both changed `README.md` when
/// `clash` is set.
fn diverged(clash: bool) -> Option<common::TestRepo> {
    let t = common::init_with_commit()?;
    t.git(&["checkout", "-q", "-b", "feature"]);
    t.write("feature.txt", "feature\n");
    if clash {
        t.write("README.md", "feature side\n");
    }
    t.commit_all("feature work");
    t.git(&["checkout", "-q", "main"]);
    t.write("main.txt", "main\n");
    if clash {
        t.write("README.md", "main side\n");
    }
    t.commit_all("main work");
    t.git(&["checkout", "-q", "feature"]);
    Some(t)
}

#[test]
fn a_clean_base_merges_in() {
    let Some(t) = diverged(false) else { return };
    match merge_base_in(&t.root, "main").unwrap() {
        BaseMerge::Merged { commit } => assert_eq!(commit, t.git(&["rev-parse", "HEAD"])),
        other => panic!("{other:?}"),
    }
    assert!(t.exists("main.txt"));
    assert!(!merge_in_progress(&t.root).unwrap());
    assert_eq!(merge_base_in(&t.root, "main").unwrap(), BaseMerge::UpToDate);
}

#[test]
fn conflicts_stay_for_the_agent_and_block_finishing() {
    let Some(t) = diverged(true) else { return };
    let conflicts = BaseMerge::Conflicts {
        files: vec!["README.md".to_owned()],
    };
    assert_eq!(merge_base_in(&t.root, "main").unwrap(), conflicts);
    assert!(merge_in_progress(&t.root).unwrap());
    assert_eq!(conflicted_files(&t.root).unwrap(), ["README.md"]);
    // Asking again reports the same merge instead of starting another.
    assert_eq!(merge_base_in(&t.root, "main").unwrap(), conflicts);
    assert!(matches!(finish_merge(&t.root), Err(Error::InvalidInput(_))));

    // Staging the file with its markers still left in doesn't count as resolved.
    t.git(&["add", "README.md"]);
    assert!(conflicted_files(&t.root).unwrap().is_empty());
    assert_eq!(files_with_conflict_markers(&t.root).unwrap(), ["README.md"]);
    assert!(matches!(finish_merge(&t.root), Err(Error::InvalidInput(_))));

    t.write("README.md", "both sides\n");
    let commit = finish_merge(&t.root).unwrap();
    assert_eq!(commit, t.git(&["rev-parse", "HEAD"]));
    assert!(!merge_in_progress(&t.root).unwrap());
    assert_eq!(t.git(&["rev-list", "--count", "HEAD^@"]), "3");
}

#[test]
fn uncommitted_work_and_bad_names_are_refused() {
    let Some(t) = diverged(false) else { return };
    assert!(matches!(
        merge_base_in(&t.root, "--force"),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        merge_base_in(&t.root, "nope"),
        Err(Error::InvalidInput(_))
    ));
    t.write("feature.txt", "changed\n");
    assert!(matches!(
        merge_base_in(&t.root, "main"),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(finish_merge(&t.root), Err(Error::InvalidInput(_))));
}
