use super::*;
use perihelion_core::now_ms;

struct Fixture {
    _temp: tempfile::TempDir,
    engine: Engine,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let engine = Engine::in_memory(&root.join("data")).unwrap();
        Self {
            _temp: temp,
            engine,
            home,
        }
    }

    fn repo(&self, name: &str) -> PathBuf {
        let dir = self.home.join(name);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        dir
    }

    fn write(&self, path: &str, lines: &[Value]) -> PathBuf {
        let path = self.home.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn claude(&self, project: &Path, id: &str, prompt: &str) -> PathBuf {
        self.write(
            &format!(".claude/projects/p/{id}.jsonl"),
            &[
                serde_json::json!({"type":"user","cwd":project,"sessionId":id,
                    "message":{"role":"user","content":prompt}}),
                serde_json::json!({"type":"assistant",
                    "message":{"role":"assistant","content":[{"type":"text","text":"Done."},{"type":"tool_use"}]}}),
            ],
        )
    }

    fn homes(&self) -> HistoryHomes {
        HistoryHomes::under(&self.home, &|_, _| None, &|_| true)
    }

    fn scan(&self) -> HistoryScan {
        self.engine.scan_histories(&self.homes(), now_ms()).unwrap()
    }

    fn import(&self, found: &[FoundProject]) -> ImportReport {
        self.engine
            .import_histories(found, now_ms(), &mut |_| {})
            .unwrap()
    }
}

#[test]
fn a_claude_project_is_found_imported_once_and_read_only() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let file = fixture.claude(&repo, "aaaa-1", "Fix the login");
    for id in ["aaaa-2", "aaaa-3"] {
        fixture.claude(&repo, id, "<command-name>/review</command-name>");
    }
    let before = std::fs::read(&file).unwrap();
    let scan = fixture.scan();
    assert_eq!(scan.projects.len(), 1);
    let found = &scan.projects[0];
    assert_eq!(
        (found.sessions, found.preselected, found.git),
        (3, true, true)
    );

    let report = fixture.import(&scan.projects);
    assert_eq!((report.projects, report.threads, report.already), (1, 3, 0));
    let project = fixture.engine.projects().unwrap().remove(0);
    let thread = fixture
        .engine
        .store()
        .get_thread(&"import-claude-code-aaaa-1".into())
        .unwrap()
        .unwrap();
    assert_eq!(thread.project_id, project.id);
    assert_eq!(thread.title, "Fix the login");
    // Claude Code runs on Perihelion's accounts: no terminal session to resume.
    assert!(thread.active_session_id.is_none());
    let items = fixture.engine.store().list_items(&thread.id).unwrap();
    assert_eq!(
        items
            .iter()
            .map(|i| (i.kind, i.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (ItemKind::UserMessage, "Fix the login"),
            (ItemKind::AssistantMessage, "Done."),
        ]
    );

    let again = fixture.scan();
    assert!(again.projects[0].added && !again.projects[0].preselected);
    let report = fixture.import(&again.projects);
    assert_eq!((report.threads, report.already), (0, 3));
    assert_eq!(fixture.engine.projects().unwrap().len(), 1);
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[test]
fn codex_keeps_its_session_for_resume_and_skips_its_subagents() {
    let fixture = Fixture::new();
    let repo = fixture.repo("tool");
    let id = "019a0000-0000-7000-8000-000000000001";
    fixture.write(
        &format!(".codex/sessions/2026/01/02/rollout-2026-01-02T00-00-00-{id}.jsonl"),
        &[
            serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":repo}}),
            serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user",
                "content":[{"type":"input_text","text":"<environment_context>x</environment_context>"}]}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"Add a test"}}),
            serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant",
                "content":[{"type":"output_text","text":"Added."}]}}),
        ],
    );
    fixture.write(
        ".codex/sessions/2026/01/02/rollout-sub.jsonl",
        &[serde_json::json!({"type":"session_meta",
            "payload":{"id":"sub","cwd":repo,"source":{"subagent":"review"}}})],
    );
    let scan = fixture.scan();
    assert_eq!(scan.projects[0].sessions, 1);
    assert!(!scan.projects[0].preselected);
    assert_eq!(fixture.import(&scan.projects).threads, 1);
    let thread = fixture
        .engine
        .store()
        .get_thread(&format!("import-codex-{id}").into())
        .unwrap()
        .unwrap();
    let session = fixture
        .engine
        .store()
        .get_session(thread.active_session_id.as_ref().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(session.native_session_id.as_deref(), Some(id));
    let texts: Vec<_> = fixture
        .engine
        .store()
        .list_items(&thread.id)
        .unwrap()
        .into_iter()
        .map(|item| item.text)
        .collect();
    assert_eq!(texts, ["Add a test", "Added."]);
}

#[test]
fn pi_follows_the_active_branch() {
    let fixture = Fixture::new();
    let repo = fixture.repo("pi-app");
    let message = |id: &str, parent: Option<&str>, role: &str, text: &str| {
        serde_json::json!({"type":"message","id":id,"parentId":parent,
            "message":{"role":role,"content":text}})
    };
    fixture.write(
        ".pi/agent/sessions/x/one.jsonl",
        &[
            serde_json::json!({"type":"session","id":"pi-1","cwd":repo}),
            message("a", None, "user", "First"),
            message("b", Some("a"), "user", "Abandoned"),
            message("c", Some("a"), "assistant", "Kept"),
        ],
    );
    assert_eq!(fixture.import(&fixture.scan().projects).threads, 1);
    let texts: Vec<_> = fixture
        .engine
        .store()
        .list_items(&"import-pi-pi-1".into())
        .unwrap()
        .into_iter()
        .map(|item| item.text)
        .collect();
    assert_eq!(texts, ["First", "Kept"]);
}

#[test]
fn scratch_folders_old_and_bad_conversations_are_left_out() {
    let fixture = Fixture::new();
    fixture.claude(&fixture.home.clone(), "home-1", "In home");
    std::fs::create_dir_all(fixture.home.join("Downloads/x")).unwrap();
    fixture.claude(&fixture.home.join("Downloads/x"), "down-1", "In downloads");
    let repo = fixture.repo("app");
    let old = fixture.claude(&repo, "old-1", "Long ago");
    let month_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 86_400);
    File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(month_ago)
        .unwrap();
    fixture.write(
        ".claude/projects/p/empty-1.jsonl",
        &[serde_json::json!({"type":"summary","cwd":repo})],
    );
    fixture.write(
        ".claude/projects/p/err-1.jsonl",
        &[
            serde_json::json!({"type":"user","cwd":repo,"message":{"content":"hi"}}),
            serde_json::json!({"type":"assistant",
                "message":{"model":"<synthetic>","content":"Invalid API key"}}),
        ],
    );
    let scan = fixture.scan();
    assert_eq!(scan.projects.len(), 1);
    let report = fixture.import(&scan.projects);
    assert_eq!(report.threads, 0);
    assert_eq!(report.left_out[&LeftOut::Older], 1);
    assert_eq!(report.left_out[&LeftOut::Unreadable], 2);
}

#[cfg(unix)]
#[test]
fn links_are_not_followed_out_of_the_agents_folder() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    let outside = fixture.write(
        "elsewhere/secret-1.jsonl",
        &[serde_json::json!({"type":"user","cwd":repo,"message":{"content":"secret"}})],
    );
    let projects = fixture.home.join(".claude/projects");
    std::fs::create_dir_all(projects.join("p")).unwrap();
    std::os::unix::fs::symlink(&outside, projects.join("p/link-1.jsonl")).unwrap();
    std::os::unix::fs::symlink(outside.parent().unwrap(), projects.join("linked")).unwrap();
    assert!(fixture.scan().projects.is_empty());
    assert!(open_plain(&projects.join("p/link-1.jsonl")).is_err());
}

#[test]
fn a_long_conversation_keeps_its_first_request_and_the_latest_messages() {
    let mut window = Window::default();
    window.push(ItemKind::UserMessage, "first".into(), 0);
    for at in 1..=300 {
        window.push(ItemKind::AssistantMessage, format!("m{at}"), at);
    }
    let (messages, shortened) = window.messages();
    assert!(shortened);
    assert_eq!(messages.len(), MAX_MESSAGES);
    assert_eq!(messages[0].1, "first");
    assert_eq!(messages.last().unwrap().1, "m300");
}

/// The imported chat of `id`, its history holding "Fix the login".
fn imported(fixture: &Fixture, provider: &str, id: &str) -> ThreadId {
    fixture.import(&fixture.scan().projects);
    format!("import-{provider}-{id}").into()
}

/// What the agent of `provider` is sent for the next message.
fn next_prompt(
    fixture: &Fixture,
    thread: &ThreadId,
    provider: &str,
    model: Option<&str>,
    alive: bool,
) -> crate::TurnPlan {
    let mut agent = fixture
        .engine
        .agents()
        .into_iter()
        .find(|a| a.provider == provider)
        .unwrap();
    if let Some(model) = model {
        agent.model = model.to_owned();
    }
    fixture
        .engine
        .begin_turn(thread, &agent, "And now?", alive)
        .unwrap()
}

#[test]
fn an_imported_claude_chat_hands_its_history_to_the_first_turn() {
    let fixture = Fixture::new();
    let repo = fixture.repo("app");
    fixture.claude(&repo, "aaaa-1", "Fix the login");
    let thread = imported(&fixture, "claude-code", "aaaa-1");
    fixture
        .engine
        .add_provider_account("claude-code", "test")
        .unwrap();
    let plan = next_prompt(&fixture, &thread, "claude-code", None, false);
    assert!(plan.handoff.is_some());
    assert!(
        plan.prompt_text.contains("Fix the login"),
        "{}",
        plan.prompt_text
    );
}

/// A Codex rollout in `repo` that says "Fix the login".
fn codex(fixture: &Fixture, repo: &Path, id: &str) {
    fixture.write(
        &format!(".codex/sessions/2026/01/01/rollout-{id}.jsonl"),
        &[
            serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":repo}}),
            serde_json::json!({"type":"event_msg",
                "payload":{"type":"user_message","message":"Fix the login"}}),
        ],
    );
}

#[test]
fn a_resumed_codex_session_is_not_sent_its_own_history() {
    let fixture = Fixture::new();
    codex(&fixture, &fixture.repo("app"), "cccc-1");
    let thread = imported(&fixture, "codex", "cccc-1");
    let plan = next_prompt(&fixture, &thread, "codex", None, true);
    assert!(plan.handoff.is_none());
    assert!(!plan.needs_new_native_session);
    assert!(
        !plan.prompt_text.contains("Fix the login"),
        "{}",
        plan.prompt_text
    );
}

#[test]
fn another_codex_model_or_a_lost_session_gets_the_imported_history() {
    for (model, alive) in [(Some("another-model"), true), (None, false)] {
        let fixture = Fixture::new();
        codex(&fixture, &fixture.repo("app"), "cccc-1");
        let thread = imported(&fixture, "codex", "cccc-1");
        let plan = next_prompt(&fixture, &thread, "codex", model, alive);
        assert!(plan.handoff.is_some(), "{model:?} {alive}");
        assert!(
            plan.prompt_text.contains("Fix the login"),
            "{}",
            plan.prompt_text
        );
    }
}

#[test]
fn a_fork_of_an_imported_chat_is_told_what_was_said() {
    let fixture = Fixture::new();
    codex(&fixture, &fixture.repo("app"), "cccc-1");
    let thread = imported(&fixture, "codex", "cccc-1");
    let fork = fixture.engine.fork_thread(&thread, None, "Fork").unwrap();
    let plan = next_prompt(&fixture, &fork.id, "codex", None, false);
    assert!(
        plan.prompt_text.contains("Fix the login"),
        "{}",
        plan.prompt_text
    );
}

#[test]
fn two_imports_at_once_make_one_project_and_one_chat_each() {
    for _ in 0..30 {
        let fixture = Fixture::new();
        let repo = fixture.repo("app");
        for id in ["aaaa-1", "aaaa-2", "aaaa-3"] {
            fixture.claude(&repo, id, "Fix the login");
        }
        let found = fixture.scan().projects;
        let start = std::sync::Barrier::new(2);
        let reports = std::thread::scope(|scope| {
            [(); 2]
                .map(|()| {
                    scope.spawn(|| {
                        start.wait();
                        fixture.import(&found)
                    })
                })
                .map(|job| job.join().unwrap())
        });
        assert_eq!(fixture.engine.projects().unwrap().len(), 1);
        assert_eq!(reports.iter().map(|r| r.threads).sum::<usize>(), 3);
        for report in reports {
            assert_eq!(report.threads + report.already, 3, "{report:?}");
            assert!(
                report.left_out.is_empty() && report.failed.is_empty(),
                "{report:?}"
            );
        }
    }
}

#[test]
fn a_file_over_the_size_limit_is_not_said_to_fit_a_later_import() {
    let fixture = Fixture::new();
    let file = fixture.claude(&fixture.repo("app"), "aaaa-1", "Fix the login");
    // Sparse: takes no room.
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_len(MAX_FILE_BYTES + 1)
        .unwrap();
    let report = fixture.import(&fixture.scan().projects);
    assert_eq!(report.left_out, [(LeftOut::TooLarge, 1)].into());
}
