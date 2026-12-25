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
