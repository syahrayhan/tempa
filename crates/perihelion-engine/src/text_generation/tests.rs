//! Stand-in CLIs and a local HTTP server; nothing here reaches a provider.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::*;
use crate::threads::Isolation;

struct Fixture {
    engine: Engine,
    project: perihelion_core::Project,
    dir: tempfile::TempDir,
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn repository(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.email", "t@example.com"]);
    git(dir, &["config", "user.name", "T"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", "feat: start"]);
}

/// A model as `codex debug models` lists it, with the tools it brings.
const CODEX_MODELS: &str = r#"{"models":[{"slug":"gpt-6-luna","shell_type":"unified_exec","apply_patch_tool_type":"freeform","tool_mode":"code_mode_only","multi_agent_version":"v2","experimental_supported_tools":["clock"],"supports_search_tool":true,"input_modalities":["text","image"]},{"slug":"big-model"}]}"#;

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("widget");
    repository(&repo);
    let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
    let project = engine.add_project(&repo).unwrap();
    Fixture {
        engine,
        project,
        dir,
    }
}

impl Fixture {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    /// Makes `provider`'s CLI a script that records its run and answers
    /// `answer`.
    #[cfg(unix)]
    fn stand_in(&self, provider: &'static str, answer: &str, before: &str) {
        use std::os::unix::fs::PermissionsExt;
        let dir = self.dir.path().display();
        std::fs::write(self.path("answer"), answer).unwrap();
        let record = format!(
            "printf '%s\\n' \"$@\" >'{dir}/args'\nenv >'{dir}/env'\npwd >'{dir}/cwd'\n\
             cat >'{dir}/stdin'\necho run >>'{dir}/runs'\n{before}"
        );
        let body = if provider == "codex" {
            format!(
                "case \" $* \" in *' mcp list '*)\n\
                 echo '[{{\"name\":\"notes\",\"enabled\":true}},{{\"name\":\"old\",\"enabled\":false}}]'\n\
                 exit 0;;\nesac\n\
                 case \" $* \" in *' debug models --bundled '*)\n\
                 echo '{CODEX_MODELS}'\nexit 0;;\nesac\n{record}\n\
                 for a; do case $a in model_catalog_json=*) f=${{a#*=\\\"}}; cat \"${{f%\\\"}}\" >'{dir}/models';; esac; done\n\
                 while [ $# -gt 0 ]; do [ \"$1\" = --output-last-message ] && out=$2; shift; done\n\
                 cat '{dir}/answer' >\"$out\"\n\
                 echo '{{\"type\":\"turn.completed\"}}'"
            )
        } else {
            format!(
                "{record}\nprintf '{{\"type\":\"result\",\"structured_output\":%s}}' \"$(cat '{dir}/answer')\""
            )
        };
        let path = self.path(&format!("fake-{provider}"));
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        self.engine
            .inner
            .writer_clis
            .lock()
            .unwrap()
            .insert(provider, path);
    }

    fn agent(&self, provider: &str) -> AgentChoice {
        self.engine
            .workspace_agents()
            .into_iter()
            .find(|a| a.provider == provider)
            .unwrap()
    }

    /// A chat whose first message went to `provider`.
    fn chat(&self, provider: &str, isolation: Isolation) -> ThreadId {
        let thread = self
            .engine
            .create_thread(&self.project.id, "New chat", isolation)
            .unwrap();
        let choice = self.agent(provider).with_model("big-model");
        self.engine
            .begin_turn(&thread.id, &choice, "Please add a search box", false)
            .unwrap();
        thread.id
    }

    fn name_branch(&self, id: &ThreadId, message: &str) -> Option<String> {
        let written = self.engine.write_branch(id, message).unwrap()?;
        self.engine.rename_branch(id, &written).unwrap()
    }

    fn title(&self, id: &ThreadId) -> String {
        self.engine.thread_of(id).unwrap().title
    }

    fn settings(&self, change: impl FnOnce(&mut TextGenerationSettings)) {
        self.engine
            .update_settings(|s| change(&mut s.text_generation))
            .unwrap();
    }
}

#[cfg(unix)]
#[test]
fn a_provider_turned_off_for_the_project_writes_nothing() {
    let f = fixture();
    f.stand_in("codex", r#"{"title":"Search box"}"#, "");
    let id = f.chat("codex", Isolation::ProjectRoot);
    let off = crate::ProjectDefaults {
        disabled_providers: vec!["codex".into()],
        ..Default::default()
    };
    f.engine.save_project_defaults(&f.project.id, &off).unwrap();
    assert_eq!(f.engine.write_title(&id, "Add a box").unwrap(), None);
    assert_eq!(f.read("runs"), "");
}

#[cfg(unix)]
#[test]
fn a_title_comes_from_the_chats_agent_without_tools_and_never_over_a_rename() {
    let f = fixture();
    f.stand_in(
        "codex",
        r#"{"title":" \"Search box\" ","needsRefinement":false}"#,
        "",
    );
    let id = f.chat("codex", Isolation::ProjectRoot);
    f.engine
        .update_settings(|s| s.custom_title_instructions = "Use French.".into())
        .unwrap();

    let title = f
        .engine
        .write_title(&id, "Please add a search box")
        .unwrap();
    assert_eq!(title.as_deref(), Some("Search box"));
    let args = f.read("args");
    for wanted in [
        "exec",
        "--ephemeral",
        "read-only",
        "gpt-6-luna",
        "features.hooks=false",
        "features.plugins=false",
        "mcp_servers.notes.enabled=false",
    ] {
        assert!(args.lines().any(|a| a == wanted), "{wanted}: {args}");
    }
    assert!(!args.contains("mcp_servers.old"));
    let prompt = f.read("stdin");
    assert!(prompt.contains("Please add a search box"));
    assert!(prompt.contains("Title instructions from the user:\nUse French."));
    // It runs in an empty folder of its own, not the user's checkout.
    assert!(f.read("cwd").trim().ends_with("/empty"));

    assert!(
        f.engine
            .replace_title(&id, "New chat", "Search box")
            .unwrap()
    );
    f.engine.rename_thread(&id, "Mine").unwrap();
    assert!(!f.engine.replace_title(&id, "Search box", "Other").unwrap());
    f.engine.archive_thread(&id, false).unwrap();
    assert!(!f.engine.replace_title(&id, "Mine", "Other").unwrap());
    assert_eq!(f.title(&id), "Mine");
    // No session, turn or item came of it.
    assert_eq!(f.engine.store().list_runs(&id).unwrap().len(), 1);
    assert_eq!(f.engine.store().list_items(&id).unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn codex_is_offered_no_tool_and_an_answer_that_used_one_is_dropped() {
    let f = fixture();
    f.stand_in("codex", r#"{"title":"Search box"}"#, "");
    let id = f.chat("codex", Isolation::ProjectRoot);
    f.engine.write_title(&id, "hi").unwrap();
    let args = f.read("args");
    for wanted in [
        "--json",
        "features.shell_tool=false",
        "features.unified_exec=false",
        "features.view_image=false",
        "features.multi_agent=false",
        "web_search=\"disabled\"",
        "notify=[]",
    ] {
        assert!(args.lines().any(|a| a == wanted), "{wanted}: {args}");
    }
    let models: serde_json::Value = serde_json::from_str(&f.read("models")).unwrap();
    let model = &models["models"][0];
    assert_eq!(model["slug"], "gpt-6-luna");
    assert_eq!(model["shell_type"], "disabled");
    for gone in ["apply_patch_tool_type", "tool_mode", "multi_agent_version"] {
        assert!(model[gone].is_null(), "{gone}");
    }
    assert_eq!(model["experimental_supported_tools"], serde_json::json!([]));
    assert_eq!(model["input_modalities"], serde_json::json!(["text"]));

    f.stand_in(
        "codex",
        r#"{"title":"Search box"}"#,
        r#"echo '{"type":"item.completed","item":{"type":"command_execution"}}'"#,
    );
    let error = f.engine.write_title(&id, "hi").unwrap_err();
    assert!(error.to_string().contains("tool"), "{error}");
}

#[cfg(unix)]
#[test]
fn off_and_chats_of_agents_that_cannot_be_isolated_write_nothing() {
    let f = fixture();
    f.stand_in("codex", r#"{"title":"Never"}"#, "");
    let demo = f.chat("perihelion-demo", Isolation::ProjectRoot);
    assert_eq!(f.engine.write_title(&demo, "hello").unwrap(), None);
    assert!(f.engine.regenerate_title(&demo).is_err());

    let id = f.chat("codex", Isolation::ProjectRoot);
    f.settings(|s| s.model = TextModel::Off);
    assert_eq!(f.engine.write_title(&id, "hello").unwrap(), None);
    let root = Path::new(&f.project.root_path);
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    assert_eq!(
        f.engine
            .write_commit_message(Some(&id), root, false, FALLBACK_TIMEOUT)
            .unwrap(),
        None
    );
    assert_eq!(f.read("runs"), "");
}

#[cfg(unix)]
#[test]
fn a_small_model_the_account_lacks_gives_way_to_the_chats_own() {
    let f = fixture();
    f.stand_in(
        "codex",
        r#"{"title":"Search box"}"#,
        &format!(
            "if grep -qx gpt-6-luna '{}'; then echo 'model not found' >&2; exit 1; fi",
            f.path("args").display()
        ),
    );
    let id = f.chat("codex", Isolation::ProjectRoot);
    assert_eq!(
        f.engine.write_title(&id, "hi").unwrap().as_deref(),
        Some("Search box")
    );
    assert!(f.read("args").lines().any(|a| a == "big-model"));
    assert_eq!(f.read("runs").lines().count(), 2);
}

#[cfg(unix)]
#[test]
fn claude_runs_on_the_perihelion_account_with_every_tool_off() {
    let f = fixture();
    let account = f
        .engine
        .add_provider_account("claude-code", "Work")
        .unwrap();
    f.stand_in("claude-code", r#"{"title":"Search box"}"#, "");
    let id = f.chat("claude-code", Isolation::ProjectRoot);
    assert_eq!(
        f.engine.write_title(&id, "hi").unwrap().as_deref(),
        Some("Search box")
    );
    let args = f.read("args");
    let lines: Vec<&str> = args.lines().collect();
    let after = |flag: &str| lines[lines.iter().position(|a| *a == flag).unwrap() + 1];
    assert_eq!(after("--tools"), "");
    assert_eq!(after("--model"), "claude-haiku-5-5");
    assert_eq!(after("--settings"), r#"{"disableAllHooks":true}"#);
    assert_eq!(after("--permission-mode"), "dontAsk");
    assert!(lines.contains(&"--strict-mcp-config"));
    assert!(lines.contains(&"--no-session-persistence"));
    let home = f.engine.provider_account_dir(&account).unwrap();
    assert!(
        f.read("env")
            .contains(&format!("CLAUDE_CONFIG_DIR={}", home.display()))
    );
}

#[cfg(unix)]
#[test]
fn a_new_worktree_branch_takes_the_name_until_it_is_pushed() {
    let f = fixture();
    f.stand_in("codex", r#"{"branch":"Add Search!"}"#, "");
    let id = f.chat("codex", Isolation::Worktree);
    let name = f.name_branch(&id, "add a search box");
    assert_eq!(name.as_deref(), Some("perihelion/add-search"));
    let thread = f.engine.thread_of(&id).unwrap();
    assert_eq!(thread.branch, name);
    let head = perihelion_git::Repo::discover(thread.worktree_path.unwrap())
        .unwrap()
        .current_branch()
        .unwrap();
    assert_eq!(head, name);
    // Named once: not the placeholder any more.
    assert_eq!(f.name_branch(&id, "other"), None);

    // A pushed placeholder stays.
    let pushed = f.chat("codex", Isolation::Worktree);
    let branch = f.engine.thread_of(&pushed).unwrap().branch.unwrap();
    git(
        Path::new(&f.project.root_path),
        &[
            "update-ref",
            &format!("refs/remotes/origin/{branch}"),
            "HEAD",
        ],
    );
    assert_eq!(f.name_branch(&pushed, "x"), None);
    assert_eq!(f.engine.thread_of(&pushed).unwrap().branch, Some(branch));

    // One that is pushed while the name is written stays too.
    let late = f.chat("codex", Isolation::Worktree);
    let written = f.engine.write_branch(&late, "x").unwrap().unwrap();
    let branch = f.engine.thread_of(&late).unwrap().branch.unwrap();
    git(
        Path::new(&f.project.root_path),
        &[
            "update-ref",
            &format!("refs/remotes/origin/{branch}"),
            "HEAD",
        ],
    );
    assert_eq!(f.engine.rename_branch(&late, &written).unwrap(), None);

    // A second worktree's `-2` is a placeholder; a worktree the user made is
    // not one, whatever its branch is called.
    let root = Path::new(&f.project.root_path);
    let retake = |title: &str, dir: Option<&Path>| {
        let id = f.chat("codex", Isolation::Worktree);
        let thread = f.engine.thread_of(&id).unwrap();
        let branch = format!("{}-2", thread.branch.unwrap());
        match dir {
            None => {
                let dir = thread.worktree_path.unwrap();
                git(Path::new(&dir), &["checkout", "-qb", &branch]);
            }
            Some(dir) => {
                git(
                    root,
                    &[
                        "worktree",
                        "add",
                        "-q",
                        "-b",
                        &branch,
                        dir.to_str().unwrap(),
                    ],
                );
            }
        }
        f.engine
            .inner
            .store
            .modify_thread(&id, |thread| {
                thread.branch = Some(branch.clone());
                if let Some(dir) = dir {
                    thread.worktree_path = Some(dir.to_str().unwrap().into());
                }
            })
            .unwrap();
        f.name_branch(&id, title)
    };
    assert!(retake("add a search box", None).is_some());
    let mine = tempfile::tempdir().unwrap();
    assert_eq!(retake("x", Some(&mine.path().join("mine"))), None);
}

#[cfg(unix)]
#[test]
fn a_commit_message_is_cleaned_and_secrets_stay_home() {
    let f = fixture();
    f.stand_in(
        "codex",
        r#"{"subject":"feat: Add the second line.\nmore","body":" - two\u0007 "}"#,
        "",
    );
    f.settings(|s| s.style = WritingStyle::ConventionalCommits);
    let id = f.chat("codex", Isolation::ProjectRoot);
    let root = Path::new(&f.project.root_path);
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    std::fs::write(root.join(".env"), "TOKEN=hunter2\n").unwrap();
    let message = f
        .engine
        .write_commit_message(Some(&id), root, false, FALLBACK_TIMEOUT)
        .unwrap();
    assert_eq!(
        message.as_deref(),
        Some("feat: add the second line\n\n- two")
    );
    let prompt = f.read("stdin");
    assert!(prompt.contains("+two"));
    assert!(prompt.contains("Conventional Commits"));
    assert!(!prompt.contains("hunter2"));
}

#[cfg(unix)]
#[test]
fn instructions_that_link_to_a_secret_file_are_not_sent() {
    let f = fixture();
    f.stand_in("codex", r#"{"subject":"Change","body":""}"#, "");
    let id = f.chat("codex", Isolation::ProjectRoot);
    let root = Path::new(&f.project.root_path);
    std::fs::write(root.join(".env"), "TOKEN=hunter2\n").unwrap();
    std::os::unix::fs::symlink(".env", root.join("AGENTS.md")).unwrap();
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    f.engine
        .write_commit_message(Some(&id), root, false, FALLBACK_TIMEOUT)
        .unwrap();
    let prompt = f.read("stdin");
    assert!(prompt.contains("+two"));
    assert!(!prompt.contains("hunter2"), "{prompt}");
}

#[cfg(unix)]
#[test]
fn instructions_that_link_into_the_git_folder_are_not_sent() {
    let f = fixture();
    f.stand_in("codex", r#"{"subject":"Change","body":""}"#, "");
    let id = f.chat("codex", Isolation::ProjectRoot);
    let root = Path::new(&f.project.root_path);
    git(
        root,
        &["config", "remote.origin.url", "https://hunter2@host"],
    );
    std::os::unix::fs::symlink(".git/config", root.join("AGENTS.md")).unwrap();
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    f.engine
        .write_commit_message(Some(&id), root, false, FALLBACK_TIMEOUT)
        .unwrap();
    let prompt = f.read("stdin");
    assert!(prompt.contains("+two"));
    assert!(!prompt.contains("hunter2"), "{prompt}");
}

#[cfg(unix)]
#[test]
fn a_codex_model_whose_tools_stay_on_is_never_run() {
    let f = fixture();
    f.stand_in("codex", r#"{"subject":"Change","body":""}"#, "");
    let id = f.chat("codex", Isolation::ProjectRoot);
    let agent = f.agent("codex").id;
    f.settings(|s| {
        s.model = TextModel::Agent {
            agent,
            model: "newer-model".into(),
        }
    });
    let root = Path::new(&f.project.root_path);
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    let error = f
        .engine
        .write_commit_message(Some(&id), root, false, FALLBACK_TIMEOUT)
        .unwrap_err();
    assert!(error.to_string().contains("newer-model"), "{error}");
    assert_eq!(f.read("runs"), "");
    // The commit goes on under the chat's title.
    assert_eq!(
        f.engine.commit_message_or_title(&id, root, false).unwrap(),
        f.title(&id)
    );
}

#[cfg(unix)]
#[test]
fn a_folder_that_left_its_branch_while_the_message_was_written_is_not_committed() {
    let f = fixture();
    let id = f.chat("codex", Isolation::Worktree);
    let thread = f.engine.thread_of(&id).unwrap();
    let (branch, dir) = (thread.branch.unwrap(), thread.worktree_path.unwrap());
    f.stand_in(
        "codex",
        r#"{"subject":"Change","body":""}"#,
        &format!("git -C '{dir}' checkout -q --detach"),
    );
    let dir = Path::new(&dir);
    std::fs::write(dir.join("a.txt"), "two\n").unwrap();
    let error = f
        .engine
        .publish(&id, &branch, Some("Search box"), None)
        .unwrap_err();
    assert!(error.to_string().contains(&branch), "{error}");
    assert!(!perihelion_git::status(dir).unwrap().is_empty());
}

#[test]
fn an_error_that_is_cut_never_shows_a_part_of_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let key = "sk-test-0123456789abcdef";
    let said = format!("{}{key}", "x".repeat(290));
    let (url, _) = server(vec![(
        "400 Bad Request",
        String::new(),
        serde_json::json!({"error":{"message":said}}).to_string(),
    )]);
    let api = run::Api {
        kind: GeneratorKind::Custom,
        base_url: &url,
        key,
        label: "Local",
    };
    let error = api.models(dir.path()).unwrap_err();
    assert!(!error.contains("sk-test"), "{error}");
    assert!(error.contains("***"), "{error}");
}

#[test]
fn written_text_keeps_no_invisible_or_direction_characters() {
    let hidden = "\u{feff}\u{202e}Add\u{200b} \u{2066}a\u{ad} line\u{e0041}\u{2069}";
    assert_eq!(prompts::clean_title(hidden).as_deref(), Some("Add a line"));
    assert_eq!(
        prompts::clean_commit(hidden, hidden, false),
        "Add a line\n\nAdd a line"
    );
    assert_eq!(
        prompts::clean_pull_request(hidden, hidden),
        ("Add a line".to_owned(), "Add a line".to_owned())
    );
    let emoji = "Fix \u{1f468}\u{200d}\u{1f4bb} naïve café";
    assert_eq!(prompts::clean_title(emoji).as_deref(), Some(emoji));
}

#[cfg(unix)]
#[test]
fn text_never_goes_to_another_provider_than_the_chosen_one() {
    let f = fixture();
    f.stand_in("codex", r#"{"title":"Never"}"#, "");
    f.engine
        .update_settings(|s| s.default_provider_id = Some("codex".into()))
        .unwrap();
    // The chat's agent cannot write; the default one is not asked for it.
    let demo = f.chat("perihelion-demo", Isolation::ProjectRoot);
    assert_eq!(f.engine.write_title(&demo, "hi").unwrap(), None);

    let id = f.chat("codex", Isolation::ProjectRoot);
    let generator = f
        .engine
        .add_text_generator(GeneratorKind::Custom, "Local", "http://127.0.0.1:9", "")
        .unwrap();
    f.settings(|s| {
        s.model = TextModel::Generator {
            id: generator.clone(),
            model: "m".into(),
        }
    });
    f.engine
        .set_text_generator_enabled(&generator, false)
        .unwrap();
    assert_eq!(f.engine.write_title(&id, "hi").unwrap(), None);
    f.engine.remove_text_generator(&generator).unwrap();
    assert_eq!(f.engine.write_title(&id, "hi").unwrap(), None);
    assert_eq!(f.read("runs"), "");
}

#[cfg(unix)]
#[test]
fn settings_changed_during_a_run_drop_its_answer_and_stop_the_retry() {
    let f = fixture();
    let (go, started) = (f.path("go"), f.path("started"));
    let wait = format!(
        "touch '{}'; while [ ! -e '{}' ]; do sleep 0.02; done",
        started.display(),
        go.display()
    );
    let id = f.chat("codex", Isolation::ProjectRoot);
    let turn_off_during_the_run = || {
        let _ = std::fs::remove_file(&started);
        let _ = std::fs::remove_file(&go);
        f.settings(|s| s.model = TextModel::Chat);
        std::thread::scope(|scope| {
            let run = scope.spawn(|| f.engine.write_title(&id, "hi"));
            let limit = Instant::now() + Duration::from_secs(20);
            while !started.exists() && Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(20));
            }
            f.settings(|s| s.model = TextModel::Off);
            std::fs::write(&go, "").unwrap();
            run.join().unwrap()
        })
    };

    f.stand_in("codex", r#"{"title":"Late"}"#, &wait);
    assert_eq!(turn_off_during_the_run().unwrap(), None);

    // The small model fails: the chat's own is not tried any more.
    f.stand_in("codex", r#"{"title":"Late"}"#, &format!("{wait}; exit 1"));
    std::fs::remove_file(f.path("runs")).unwrap();
    assert_eq!(turn_off_during_the_run().unwrap(), None);
    assert_eq!(f.read("runs").lines().count(), 1);
}

#[cfg(unix)]
#[test]
fn a_title_written_while_a_worktree_is_removed_is_kept() {
    let f = fixture();
    let id = f.chat("codex", Isolation::Worktree);
    // Git waits on a FIFO it has to include, so the archive stops half way.
    let fifo = f.path("held");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let config = Path::new(&f.project.root_path).join(".git/config");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(&format!("[include]\n\tpath = {}\n", fifo.display()));
    std::fs::write(&config, text).unwrap();

    std::thread::scope(|scope| {
        let archive = scope.spawn(|| f.engine.archive_thread(&id, true));
        // Opens once git reads it, after the chat's row was read.
        let held = std::fs::OpenOptions::new().write(true).open(&fifo).unwrap();
        std::fs::write(f.path("free"), "").unwrap();
        std::fs::rename(f.path("free"), &fifo).unwrap();
        assert!(f.engine.replace_title(&id, "New chat", "Written").unwrap());
        drop(held);
        archive.join().unwrap().unwrap();
    });
    assert_eq!(f.title(&id), "Written");
}

#[test]
fn a_start_removes_what_crashed_runs_left_and_no_live_one() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("text-generation");
    // A crash leaves the folder and drops the lock.
    let crashed = root.join("crashed");
    std::fs::create_dir_all(&crashed).unwrap();
    std::fs::write(crashed.join("body.json"), "{}").unwrap();
    std::fs::write(crashed.join("owner"), "").unwrap();
    let live = run::RunDir::new(&root).unwrap();
    Engine::open(data.path()).unwrap();
    assert!(!crashed.exists());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    drop(live);
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn a_run_can_be_cancelled() {
    let f = fixture();
    f.stand_in("codex", r#"{"title":"late"}"#, "sleep 30");
    let id = f.chat("codex", Isolation::ProjectRoot);
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let started = Instant::now();
    let runs = f.path("runs");
    let canceller = std::thread::spawn(move || {
        while !runs.exists() && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        stop.store(true, Ordering::Relaxed);
    });
    let error =
        perihelion_git::cancellable(cancel, || f.engine.write_title(&id, "hi")).unwrap_err();
    canceller.join().unwrap();
    assert!(error.to_string().contains("Cancelled."), "{error}");
    assert!(started.elapsed() < Duration::from_secs(25));
}

/// Serves `replies` in order as `(status line, extra header, body)` and keeps
/// each request.
fn server(replies: Vec<(&'static str, String, String)>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let requests = seen.clone();
    std::thread::spawn(move || {
        for (status, header, body) in replies {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap_or(0);
                }
                // curl waits for this before a larger body.
                if line.to_ascii_lowercase().starts_with("expect:") {
                    let _ = reader.get_mut().write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                }
                request.push_str(&line);
            }
            let mut sent = vec![0; length];
            let _ = reader.read_exact(&mut sent);
            request.push_str(&String::from_utf8_lossy(&sent));
            requests.lock().unwrap().push(request);
            let _ = write!(
                reader.get_mut(),
                "HTTP/1.1 {status}\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, seen)
}

fn ok(body: serde_json::Value) -> (&'static str, String, String) {
    ("200 OK", String::new(), body.to_string())
}

const KEY: &str = "sk-test-\"quoted\\-secret";

#[test]
fn an_added_generator_writes_a_pull_request_and_its_key_stays_in_the_secret_store() {
    let f = fixture();
    let chat = |content: &str| {
        ok(serde_json::json!({"choices":[{"finish_reason":"stop","message":{"content":content}}]}))
    };
    let models = || ok(serde_json::json!({"data":[{"id":"big"},{"id":"mini-1"}]}));
    let (url, requests) = server(vec![
        models(),
        chat("OK"),
        chat("Sure:\n```json\n{\"title\":\"Add a line\",\"body\":\"## Summary\\n- two\"}\n```"),
    ]);
    let id = f
        .engine
        .add_text_generator(GeneratorKind::Custom, "Local", &url, KEY)
        .unwrap();
    assert_eq!(f.engine.test_text_generator(&id, None).unwrap(), "mini-1");
    f.settings(|s| {
        s.source_control_model = Some(TextModel::Generator {
            id: id.clone(),
            model: "mini-1".into(),
        })
    });
    let settings = f.engine.settings().unwrap();
    assert_eq!(settings.text_generators[0].models, ["big", "mini-1"]);
    assert!(!serde_json::to_string(&settings).unwrap().contains("secret"));

    let root = Path::new(&f.project.root_path);
    git(root, &["checkout", "-qb", "perihelion/line"]);
    std::fs::write(root.join("a.txt"), "two\n").unwrap();
    git(root, &["commit", "-qam", "feat: add a line"]);
    let written = f
        .engine
        .write_pull_request(None, root, FALLBACK_TIMEOUT)
        .unwrap();
    assert_eq!(
        written,
        Some(("Add a line".into(), "## Summary\n- two".into()))
    );
    let requests = requests.lock().unwrap().clone();
    assert!(
        requests[0].starts_with("GET /v1/models "),
        "{}",
        requests[0]
    );
    assert!(requests[2].starts_with("POST /v1/chat/completions "));
    assert!(requests[2].contains(&format!("Authorization: Bearer {KEY}")));
    assert!(requests[2].contains("Base branch: main"));
    assert!(requests[2].contains("feat: add a line"));

    let settings = f.engine.remove_text_generator(&id).unwrap();
    // Not handed to the chat's agent instead.
    assert_eq!(
        settings.text_generation.source_control_model,
        Some(TextModel::Off)
    );
    assert!(settings.text_generators.is_empty());
    assert_eq!(f.engine.fake_secret_count(), 0);
}

#[test]
fn an_api_error_hides_the_key_and_a_redirect_is_not_followed() {
    let f = fixture();
    let (other, elsewhere) = server(vec![ok(serde_json::json!({"data":[]}))]);
    let (url, _) = server(vec![
        (
            "401 Unauthorized",
            String::new(),
            serde_json::json!({"error":{"message":format!("Bad key {KEY}")}}).to_string(),
        ),
        (
            "302 Found",
            format!("Location: {other}/models\r\n"),
            String::new(),
        ),
    ]);
    let id = f
        .engine
        .add_text_generator(GeneratorKind::Custom, "Local", &url, KEY)
        .unwrap();
    let refused = f.engine.refresh_text_generator_models(&id).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "Local rejected the API key: Bad key ***"
    );
    let moved = f.engine.refresh_text_generator_models(&id).unwrap_err();
    assert!(moved.to_string().contains("HTTP 302"), "{moved}");
    assert!(elsewhere.lock().unwrap().is_empty());
}

#[test]
fn anthropic_requests_carry_its_headers_and_join_the_text() {
    let dir = tempfile::tempdir().unwrap();
    let (url, requests) = server(vec![ok(serde_json::json!({"stop_reason":"end_turn",
        "content":[{"type":"text","text":"O"},{"type":"text","text":"K"}]}))]);
    let api = run::Api {
        kind: GeneratorKind::Anthropic,
        base_url: &url,
        key: "k",
        label: "Anthropic",
    };
    assert_eq!(
        api.generate(dir.path(), "m", "hi", FALLBACK_TIMEOUT)
            .unwrap(),
        "OK"
    );
    let request = requests.lock().unwrap()[0].clone();
    assert!(request.starts_with("POST /v1/messages "));
    assert!(request.contains("x-api-key: k"));
    assert!(request.contains("anthropic-version: 2023-06-01"));
}

#[test]
fn only_https_or_this_computer_gets_a_key() {
    for good in [
        "https://api.example.com/v1/",
        "http://localhost:11434/v1",
        "http://127.0.0.1:1234",
        "http://[::1]:80/v1",
    ] {
        assert!(run::base_url(good).is_ok(), "{good}");
    }
    for bad in [
        "http://example.com/v1",
        "http://localhost.evil.com/v1",
        "http://127.0.0.1@evil.com/v1",
        "https://user:pass@example.com",
        "ftp://localhost",
        "https://example.com/v1?key=1",
        "https://",
        "file:///etc/passwd",
        "http://[::1]@evil.com",
    ] {
        assert!(run::base_url(bad).is_err(), "{bad}");
    }
}

#[test]
fn model_output_is_cleaned_before_it_names_anything() {
    let branch = |raw, naming| prompts::clean_branch(raw, naming, "perihelion");
    assert_eq!(
        branch("--upload-pack=x; rm", BranchNaming::Static).as_deref(),
        Some("perihelion/upload-pack-x-rm")
    );
    assert_eq!(
        branch("perihelion/add-search", BranchNaming::Static).as_deref(),
        Some("perihelion/add-search")
    );
    assert_eq!(
        branch("feat/Add search\nnoise", BranchNaming::Semantic).as_deref(),
        Some("feat/add-search")
    );
    assert_eq!(branch("../..", BranchNaming::Custom), None);
    assert_eq!(prompts::clean_title("title"), None);
    assert_eq!(
        prompts::clean_title("{\"title\":\"Login\"}").as_deref(),
        Some("Login")
    );
    assert_eq!(
        prompts::clean_commit("GitHub: Fix.", "", true),
        "GitHub: Fix"
    );
    assert_eq!(
        prompts::clean_commit("fix: GitHub login", "", true),
        "fix: GitHub login"
    );
    assert_eq!(
        prompts::clean_commit("  ", "", false),
        "Update project files"
    );
}

#[test]
fn publishing_commits_a_written_message_and_keeps_its_own_when_none_comes() {
    let f = fixture();
    let (url, _) = server(vec![ok(
        serde_json::json!({"choices":[{"finish_reason":"stop",
        "message":{"content":"{\"subject\":\"Add the second line\",\"body\":\"\"}"}}]}),
    )]);
    let id = f
        .engine
        .add_text_generator(GeneratorKind::Custom, "Local", &url, "")
        .unwrap();
    f.settings(|s| {
        s.model = TextModel::Generator {
            id: id.clone(),
            model: "mini".into(),
        }
    });
    let root = Path::new(&f.project.root_path);
    let remote = f.path("remote.git");
    std::fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare"]);
    git(root, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(root, &["checkout", "-qb", "perihelion/line"]);
    let thread = f
        .engine
        .create_thread(&f.project.id, "Second line", Isolation::ProjectRoot)
        .unwrap();
    let publish = |text: &str| {
        std::fs::write(root.join("a.txt"), text).unwrap();
        f.engine
            .publish(&thread.id, "perihelion/line", Some("Second line"), None)
            .unwrap();
        perihelion_git::recent_commit_subjects(root).unwrap()[0].clone()
    };

    assert_eq!(publish("two\n"), "Add the second line");
    // The server is gone now.
    assert_eq!(publish("three\n"), "Second line");
}

#[test]
fn a_cleanup_model_of_its_own_tidies_transcripts_and_nothing_else() {
    let f = fixture();
    let id = f
        .engine
        .add_text_generator(GeneratorKind::Custom, "Local", "http://127.0.0.1:1", "")
        .unwrap();
    f.settings(|s| s.model = TextModel::Off);
    let own = TextModel::Generator {
        id: id.clone(),
        model: "mini".into(),
    };
    f.engine
        .update_settings(|s| s.voice.cleanup_model = Some(own))
        .unwrap();
    let writers = |cleanup| {
        let purpose = Purpose {
            source_control: false,
            cleanup,
            thread: None,
        };
        f.engine.writers(purpose).unwrap().len()
    };
    assert_eq!((writers(true), writers(false)), (1, 0));
    // Its removal leaves cleanup with nobody, not with another provider.
    f.settings(|s| s.model = TextModel::Chat);
    f.engine.remove_text_generator(&id).unwrap();
    let voice = f.engine.settings().unwrap().voice;
    assert_eq!(voice.cleanup_model, Some(TextModel::Off));
}

#[cfg(unix)]
#[test]
fn writing_text_counts_as_an_agent_at_work() {
    let f = fixture();
    let wait = format!(
        "i=0; while [ ! -f '{}' ] && [ $i -lt 200 ]; do sleep 0.05; i=$((i+1)); done",
        f.path("go").display()
    );
    f.stand_in("codex", r#"{"title":"Search box"}"#, &wait);
    let id = f.chat("codex", Isolation::ProjectRoot);
    f.engine
        .store()
        .modify_thread(&id, |thread| {
            thread.status = perihelion_core::ThreadStatus::Idle
        })
        .unwrap();
    assert!(!f.engine.agents_busy());
    let busy = std::thread::scope(|scope| {
        let writing = scope.spawn(|| f.engine.write_title(&id, "hi"));
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while !f.path("runs").exists() && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let busy = f.engine.agents_busy();
        std::fs::write(f.path("go"), "").unwrap();
        writing.join().unwrap().unwrap();
        busy
    });
    assert!(busy);
    assert!(!f.engine.agents_busy());
}
