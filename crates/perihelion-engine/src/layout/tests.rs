use std::process::Command;

use perihelion_core::Thread;

use super::*;
use crate::Isolation;

/// Makes the project's worktree and one of every other repository.
const CREATE: &str = r#"git worktree add -b "$PERIHELION_WORKTREE_BRANCH" "$PERIHELION_WORKTREE_PROJECT_PATH" || exit 1
for repo in $PERIHELION_WORKTREE_REPOSITORIES; do
  git -C "$repo" worktree add -b "$PERIHELION_WORKTREE_BRANCH" "$PERIHELION_WORKTREE_PROJECT_PATH+$(basename "$repo")" || exit 1
done"#;

struct Fixture {
    tmp: tempfile::TempDir,
    engine: Engine,
    project: Project,
    app: PathBuf,
    api: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = |name: &str| {
        let dir = tmp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["commit", "-q", "--allow-empty", "-m", "init"]);
        dir.canonicalize().unwrap()
    };
    let (app, api) = (repo("app"), repo("api"));
    let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
    let project = engine.add_project(&app).unwrap();
    engine.link_repo(&project.id, &api).unwrap();
    Fixture {
        tmp,
        engine,
        project,
        app,
        api,
    }
}

impl Fixture {
    fn declare(&self, create: &str, remove: Option<&str>) {
        let config = serde_json::json!({"worktreeLayout": {"create": create, "remove": remove}});
        std::fs::write(self.app.join("perihelion.json"), config.to_string()).unwrap();
    }

    /// What the card above the composer does.
    fn allow(&self) {
        let fingerprint = ProjectConfig::load(&self.app).unwrap().fingerprint();
        self.engine
            .trust_project_scripts(&self.project.id, &fingerprint)
            .unwrap();
    }

    fn chat(&self) -> Result<Thread> {
        self.engine
            .create_thread(&self.project.id, "t", Isolation::Worktree)
    }

    /// How many worktrees the repository has besides its own checkout.
    fn added(&self, repo: &Path) -> usize {
        let repo = perihelion_git::Repo::discover(repo).unwrap();
        listed(&repo).unwrap().len() - 1
    }
}

#[test]
fn only_the_text_the_user_allowed_runs() {
    let f = fixture();
    let ran = f.tmp.path().join("ran");
    f.declare(&format!("touch {}; {CREATE}", ran.display()), None);
    let error = f.chat().unwrap_err().to_string();
    assert!(error.contains("nobody has allowed"), "{error}");
    assert!(!ran.exists());
    f.allow();
    f.chat().unwrap();
    assert!(ran.exists());
    std::fs::remove_file(&ran).unwrap();
    // One changed character asks again.
    f.declare(&format!("touch {};  {CREATE}", ran.display()), None);
    assert!(f.chat().is_err());
    assert!(!ran.exists());

    // The approval, which holds the text, goes with the project.
    let approval = crate::worktree_setup::trust_key(&f.project.id);
    let saved = || f.engine.inner.store.get_setting(&approval).unwrap();
    f.allow();
    assert!(saved().is_some());
    f.engine.remove_project(&f.project.id).unwrap();
    assert_eq!(saved(), None);
}

#[test]
fn the_command_makes_the_checkouts_in_the_chats_own_folder() {
    let f = fixture();
    let out = f.tmp.path().join("removed");
    f.declare(
        CREATE,
        Some(&format!(
            "echo \"$PERIHELION_WORKTREE_BRANCH\" > {}",
            out.display()
        )),
    );
    f.allow();
    let thread = f.chat().unwrap();
    let main = PathBuf::from(thread.worktree_path.clone().unwrap());
    let root = layout_root(&main).unwrap().to_path_buf();
    let beside = linked_worktree_dir(&main, "api");
    assert!(main.join(".git").is_file() && beside.join(".git").is_file());
    assert_eq!(f.engine.thread_repos(&thread).unwrap()[0].path, beside);
    // Storage cleanup sees both checkouts.
    let made = f.engine.made_worktrees();
    let found = |dir: &Path| made.iter().any(|m| m.canonicalize().unwrap() == dir);
    assert!(found(&main) && found(&beside), "{made:?}");

    f.engine.delete_thread(&thread.id, true).unwrap();
    assert!(!root.exists());
    assert_eq!(f.added(&f.app) + f.added(&f.api), 0);
    let told = std::fs::read_to_string(&out).unwrap();
    assert_eq!(told.trim(), thread.branch.unwrap());
}

#[test]
fn a_remove_command_waits_until_every_checkout_may_go() {
    let f = fixture();
    let out = f.tmp.path().join("removed");
    f.declare(CREATE, Some(&format!("touch {}", out.display())));
    f.allow();
    let thread = f.chat().unwrap();
    let main = PathBuf::from(thread.worktree_path.clone().unwrap());
    let beside = linked_worktree_dir(&main, "api");
    std::fs::write(beside.join("note"), "only here").unwrap();
    f.engine.delete_thread(&thread.id, true).unwrap();
    assert!(!out.exists());
    assert!(beside.join("note").exists());
}

/// A `remove` that takes the chat's whole folder, as many do.
const REMOVE_ALL: &str = r#"rm -rf "$PERIHELION_WORKTREE_ROOT"; git worktree prune
for repo in $PERIHELION_WORKTREE_REPOSITORIES; do git -C "$repo" worktree prune; done"#;

/// A chat of a project whose `remove` is [`REMOVE_ALL`], and its two checkouts.
fn chat_to_remove(f: &Fixture) -> (Thread, PathBuf, PathBuf) {
    f.declare(CREATE, Some(REMOVE_ALL));
    f.allow();
    let thread = f.chat().unwrap();
    let main = PathBuf::from(thread.worktree_path.clone().unwrap());
    let beside = linked_worktree_dir(&main, "api");
    (thread, main, beside)
}

#[test]
fn remove_is_skipped_over_work_in_an_unlinked_repository() {
    let f = fixture();
    let (thread, _, beside) = chat_to_remove(&f);
    std::fs::write(beside.join("note"), "only here").unwrap();
    let api = f.engine.linked_repos(&f.project.id).unwrap().remove(0);
    f.engine.unlink_repo(&f.project.id, &api.root_path).unwrap();
    f.engine.delete_thread(&thread.id, true).unwrap();
    assert!(beside.join("note").exists());
}

#[test]
fn remove_is_skipped_over_a_loose_file() {
    let f = fixture();
    let (thread, main, _) = chat_to_remove(&f);
    let notes = layout_root(&main).unwrap().join("notes.md");
    std::fs::write(&notes, "only here").unwrap();
    let kept = f.engine.delete_thread(&thread.id, true).unwrap();
    assert!(notes.exists());
    assert!(main.exists(), "all stays, so that remove can run later");
    let root = layout_root(&main).unwrap();
    assert!(kept.contains(&root.join("notes.md")), "{kept:?}");
    assert!(kept.contains(&root.to_path_buf()), "{kept:?}");
}

/// Beside the checkouts: a file, a build folder and a link.
const CREATE_MORE: &str = r#"printf generated > "$PERIHELION_WORKTREE_ROOT/settings.env"
mkdir -p "$PERIHELION_WORKTREE_ROOT/build"; echo out > "$PERIHELION_WORKTREE_ROOT/build/out"
ln -s "$PERIHELION_PROJECT_ROOT" "$PERIHELION_WORKTREE_ROOT/source""#;

#[test]
fn what_create_left_goes_with_remove() {
    let f = fixture();
    f.declare(&format!("{CREATE}\n{CREATE_MORE}"), Some(REMOVE_ALL));
    f.allow();
    let thread = f.chat().unwrap();
    let main = PathBuf::from(thread.worktree_path.clone().unwrap());
    let root = layout_root(&main).unwrap().to_path_buf();
    std::fs::write(root.join(".DS_Store"), "finder").unwrap();
    std::fs::create_dir(root.join("empty")).unwrap();
    std::fs::write(root.join("build/more"), "built later").unwrap();
    let kept = f.engine.delete_thread(&thread.id, true).unwrap();
    assert!(!root.exists(), "{kept:?}");
    assert!(kept.is_empty(), "{kept:?}");
    assert!(f.app.join(".git").is_dir(), "the link was not followed");
}

#[test]
fn what_changed_since_create_keeps_the_folder() {
    let f = fixture();
    f.declare(&format!("{CREATE}\n{CREATE_MORE}"), Some(REMOVE_ALL));
    f.allow();
    let thread = f.chat().unwrap();
    let main = PathBuf::from(thread.worktree_path.clone().unwrap());
    let root = layout_root(&main).unwrap().to_path_buf();
    std::fs::write(root.join("settings.env"), "my own secret").unwrap();
    git(&root.join("build"), &["init", "-q"]);

    let at = perihelion_core::now_ms() + 48 * 60 * 60 * 1000;
    let held = f.engine.layout_held(&main).unwrap().to_string();
    assert!(held.contains("build, settings.env"), "{held}");
    let kept = f.engine.delete_thread(&thread.id, true).unwrap();
    assert!(kept.contains(&root.join("settings.env")), "{kept:?}");
    assert!(main.exists() && root.join("settings.env").exists());
    // Settings → Worktrees says the same, and removes all once it is away.
    let unused = || {
        f.engine
            .plan_cleanup(crate::CleanupScope::Unused, &[], at, &|_| Ok(None))
            .unwrap()
    };
    let plan = unused();
    assert!(plan.candidates.is_empty(), "{plan:?}");
    let reason = &plan.report.entries[0].reason;
    assert!(reason.contains("settings.env"), "{reason}");
    std::fs::remove_file(root.join("settings.env")).unwrap();
    std::fs::remove_dir_all(root.join("build")).unwrap();
    let plan = unused();
    let mut report = plan.report;
    for candidate in &plan.candidates {
        f.engine
            .remove_candidate(candidate, &[], at, &mut report)
            .unwrap();
    }
    assert!(!root.exists(), "{report:?}");
}

#[test]
fn remove_does_not_take_the_commits_only_a_branch_holds() {
    let f = fixture();
    let drop_branches = format!(
        "{REMOVE_ALL}\ngit branch -D \"$PERIHELION_WORKTREE_BRANCH\"\n\
         for repo in $PERIHELION_WORKTREE_REPOSITORIES; do \
         git -C \"$repo\" branch -D \"$PERIHELION_WORKTREE_BRANCH\"; done"
    );
    // Also when it fails after that, and when it takes the name for itself.
    let then_take_the_name =
        format!("{drop_branches}\ngit branch \"$PERIHELION_WORKTREE_BRANCH\" main\nexit 1");
    for (remove, taken) in [(drop_branches, false), (then_take_the_name, true)] {
        f.declare(CREATE, Some(&remove));
        f.allow();
        let thread = f.chat().unwrap();
        let main = PathBuf::from(thread.worktree_path.clone().unwrap());
        let branch = thread.branch.clone().unwrap();
        git(&main, &["commit", "-q", "--allow-empty", "-m", "only here"]);
        let tip = git(&main, &["rev-parse", "HEAD"]);
        f.engine.delete_thread(&thread.id, true).unwrap();
        let name = if taken { format!("{branch}-2") } else { branch };
        assert_eq!(git(&f.app, &["rev-parse", &name]), tip);
        let told = f.engine.take_worktree_warning(&main);
        match taken {
            true => {
                let told = told.unwrap();
                assert!(
                    told.contains(&name) && told.contains("exit code 1"),
                    "{told}"
                );
            }
            false => assert_eq!(told, None),
        }
        // A branch whose commits are on main may go.
        if !taken {
            let gone = perihelion_git::branch_tip(&f.api, &name).unwrap();
            assert_eq!(gone, None);
        }
    }
}

#[test]
fn a_checkout_of_another_repository_is_not_taken() {
    let f = fixture();
    let other = f.tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q", "-b", "main"]);
    git(&other, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let at = "\"$PERIHELION_WORKTREE_ROOT/libs/other\"";
    f.declare(
        &format!(
            "{CREATE}\ngit -C {} worktree add -q -b extra {at}",
            other.display()
        ),
        Some(REMOVE_ALL),
    );
    f.allow();
    let error = f.chat().unwrap_err().to_string();
    let other = other.canonicalize().unwrap();
    assert!(error.contains(&format!("{}", other.display())), "{error}");
    assert_eq!(f.added(&other), 1, "not ours to take away");
    assert_eq!(f.added(&f.app) + f.added(&f.api), 0);
}

#[test]
fn a_failed_command_takes_back_clean_checkouts_and_keeps_work() {
    let f = fixture();
    f.declare(&format!("{CREATE}\nexit 3"), None);
    f.allow();
    let error = f.chat().unwrap_err().to_string();
    assert!(error.contains("exit code 3"), "{error}");
    assert_eq!(f.added(&f.app) + f.added(&f.api), 0);
    let folders = f.tmp.path().join("data/worktrees/app");
    assert_eq!(std::fs::read_dir(&folders).unwrap().count(), 0);

    f.declare(
        &format!("{CREATE}\necho work > \"$PERIHELION_WORKTREE_PROJECT_PATH/note\"\nexit 1"),
        None,
    );
    f.allow();
    assert!(f.chat().is_err());
    assert_eq!(f.added(&f.app), 1, "the one with work stays");
    assert_eq!(f.added(&f.api), 0);
}

#[test]
fn only_linked_worktrees_on_the_branch_inside_the_folder_are_taken() {
    let f = fixture();
    let outside = f.tmp.path().join("outside");
    let at = "\"$PERIHELION_WORKTREE_PROJECT_PATH\"";
    let cases = [
        // Nothing at all.
        "true".to_owned(),
        // A clone is not a worktree.
        format!("git clone -q . {at}"),
        // Another branch.
        format!("git worktree add -q -b other {at}"),
        // A link that leads out of the folder.
        format!(
            "git worktree add -q -b \"$PERIHELION_WORKTREE_BRANCH\" {0} && ln -s {0} {at}",
            outside.display()
        ),
        // A worktree where none belongs.
        format!(
            "{CREATE}\ngit -C \"$PERIHELION_WORKTREE_REPOSITORIES\" worktree add -q -b extra \
             \"$PERIHELION_WORKTREE_ROOT/api\""
        ),
    ];
    for create in cases {
        f.declare(&create, None);
        f.allow();
        assert!(f.chat().is_err(), "{create}");
    }
    assert!(outside.join(".git").is_file(), "never followed");
}

#[test]
fn an_agent_needs_full_access_to_run_it() {
    let f = fixture();
    f.declare(CREATE, None);
    f.allow();
    let parent = f
        .engine
        .create_thread(&f.project.id, "p", Isolation::ProjectRoot)
        .unwrap();
    let ask = || {
        f.engine
            .create_child_thread(&parent, "part", Isolation::Worktree)
    };
    f.engine
        .set_chat_runtime_mode(&parent.id, RuntimeMode::ApprovalRequired)
        .unwrap();
    assert!(ask().unwrap_err().to_string().contains("Full access"));
    f.engine
        .set_chat_runtime_mode(&parent.id, RuntimeMode::FullAccess)
        .unwrap();
    ask().unwrap();
}

/// [`CREATE`] from the base the app names, as T3 Code's documents show it.
fn create_from_base() -> String {
    CREATE.replace(" || exit 1", " ${PERIHELION_WORKTREE_BASE:-HEAD} || exit 1")
}

#[test]
fn a_base_a_linked_repository_lacks_goes_by_its_plain_name() {
    let f = fixture();
    f.declare(&create_from_base(), None);
    f.allow();
    // Only the project has a remote.
    let head = git(&f.app, &["rev-parse", "HEAD"]);
    let remote = "refs/remotes/origin/main";
    git(&f.app, &["update-ref", remote, head.trim()]);
    f.chat().unwrap();
    assert_eq!((f.added(&f.app), f.added(&f.api)), (1, 1));
    let sources = |repos: &[&PathBuf]| -> Vec<(PathBuf, PathBuf)> {
        repos
            .iter()
            .map(|r| (r.to_path_buf(), PathBuf::new()))
            .collect()
    };
    assert_eq!(base_name(remote, &sources(&[&f.app])), "origin/main");
    assert_eq!(base_name(remote, &sources(&[&f.app, &f.api])), "main");
    // The project lacks a branch of its own too: its remote's one stays.
    git(&f.app, &["checkout", "-q", "-b", "work"]);
    git(&f.app, &["branch", "-D", "main"]);
    assert_eq!(
        base_name(remote, &sources(&[&f.app, &f.api])),
        "origin/main"
    );
}

#[test]
fn parts_start_from_their_parents_work_in_every_repository() {
    let f = fixture();
    f.declare(&create_from_base(), None);
    f.allow();
    let part = || crate::Subtask {
        title: "part".into(),
        task: "go".into(),
    };
    let of = |parent: &Thread| {
        f.engine
            .set_chat_runtime_mode(&parent.id, RuntimeMode::FullAccess)
            .unwrap();
        let parts = f
            .engine
            .start_subtasks(&parent.id, &[part(), part()])
            .unwrap();
        f.engine.workdir(&parts[0]).unwrap()
    };
    // From the project's own checkout, also when the other one has no such branch.
    let root = f
        .engine
        .create_thread(&f.project.id, "root", Isolation::ProjectRoot)
        .unwrap();
    git(&f.api, &["branch", "-m", "master"]);
    of(&root);
    // From a chat with checkouts of its own, on its branch in each of them.
    let parent = f.chat().unwrap();
    let dir = f.engine.workdir(&parent).unwrap();
    let linked = linked_worktree_dir(&dir, "api");
    for dir in [&dir, &linked] {
        std::fs::write(dir.join("parent.txt"), "work").unwrap();
        git(dir, &["add", "parent.txt"]);
        git(dir, &["commit", "-qm", "work"]);
    }
    let child = of(&parent);
    assert!(child.join("parent.txt").is_file());
    assert!(
        linked_worktree_dir(&child, "api")
            .join("parent.txt")
            .is_file()
    );
    // A repository the parent goes without is not known by its branch.
    let without = f.chat().unwrap();
    let left_out = serde_json::to_string(&[f.api.to_string_lossy()]).unwrap();
    let key = format!("thread_repos_left_out.{}", without.id.as_str());
    f.engine.inner.store.set_setting(&key, &left_out).unwrap();
    let before = f.added(&f.api);
    of(&without);
    assert_eq!(f.added(&f.api), before);
}
