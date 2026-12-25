//! The send keys that move on: background start, and send and go to next.

use super::prompt_tests::{AGENT, Fake};
use super::*;
use crate::workspace::multi_model::ModelPick;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use tempa_engine::SendShortcut;

fn primary(key: &str) -> String {
    let main = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    format!("{main}-{key}")
}

impl Fake {
    fn type_message(&self, cx: &mut TestAppContext, text: &str) {
        self.act(cx, |ws, w, cx| {
            ws.composer.update(cx, |state, cx| {
                state.set_value(text.to_string(), w, cx);
                state.focus(w, cx);
            });
        });
    }

    fn press(&self, cx: &mut TestAppContext, keys: &str) {
        cx.update_window(self.frame, |_, window, app| {
            window.render_frame(app);
            window.press(keys, app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn open_id(&self, cx: &mut TestAppContext) -> ThreadId {
        self.workspace
            .read_with(cx, |ws, _| ws.open.as_ref().unwrap().thread.id.clone())
    }

    fn typed(&self, cx: &mut TestAppContext) -> String {
        self.workspace
            .read_with(cx, |ws, cx| ws.composer.read(cx).value().to_string())
    }
}

#[gpui_kit::test]
fn the_other_chord_starts_in_the_background_then_goes_to_the_next_chat(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    cx.update(|app| {
        crate::workspace::init(app);
    });

    fake.act(cx, |ws, _, _| {
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
    });

    // A new chat: sent once, and another empty draft like it opens.
    fake.type_message(cx, "first task");
    fake.press(cx, &primary("enter"));
    fake.wait(cx, |ws| {
        ws.open.as_ref().is_some_and(|o| o.thread.id != fake.thread)
            && fake.idle(ws)
            && fake.prompts().len() == 1
    });
    let draft = fake.open_id(cx);
    assert_eq!(fake.typed(cx), "");
    fake.workspace.read_with(cx, |ws, _| {
        let open = ws.open.as_ref().unwrap();
        assert!(open.items.is_empty());
        assert_eq!(open.thread.worktree_path, None);
        assert_eq!(ws.agents[ws.agent_ix].provider, fake.choice.provider);
        let sent = ws.engine.store().list_items(&fake.thread).unwrap();
        let typed = sent.iter().filter(|i| i.kind == ItemKind::UserMessage);
        assert_eq!(typed.count(), 1);
    });

    // An idle chat with the Cmd+Enter send setting needs Shift.
    fake.act(cx, |ws, w, cx| {
        ws.settings.send_shortcut = SendShortcut::CmdEnter;
        ws.composer
            .update(cx, |state, cx| state.set_submit_on_enter(false, cx));
        ws.open_thread(&fake.thread, w, cx);
    });
    let next = fake.workspace.read_with(cx, |ws, _| {
        let visible = ws.visible_threads();
        let at = visible.iter().position(|id| *id == fake.thread).unwrap();
        visible.get(at + 1).cloned()
    });
    fake.type_message(cx, "second task");
    fake.press(cx, &primary("shift-enter"));
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    match next {
        Some(next) => assert_eq!(fake.open_id(cx), next),
        None => assert_ne!(fake.open_id(cx), fake.thread),
    }
    assert_eq!(fake.typed(cx), "");

    // Nothing to send stays put and sends nothing.
    fake.act(cx, |ws, w, cx| ws.open_thread(&draft, w, cx));
    fake.type_message(cx, "");
    fake.press(cx, &primary("shift-enter"));
    assert_eq!(fake.open_id(cx), draft);
    assert_eq!(fake.prompts().len(), 2);
}

/// Makes the fake project a Git repository with a commit.
fn commit(folder: &std::path::Path) {
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(folder)
            .output()
            .unwrap();
        assert!(done.status.success(), "{args:?}");
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "start"]);
}

/// A second fake agent and the log of what reaches it.
fn add_other(fake: &Fake, cx: &mut TestAppContext) -> (String, PathBuf) {
    let log = fake._data.path().join("second");
    std::fs::write(log.with_extension("how"), "confirm").unwrap();
    let other = fake.workspace.read_with(cx, |ws, _| {
        ws.engine
            .add_custom_provider(tempa_engine::CustomProviderConfig {
                id: String::new(),
                label: "Other".into(),
                program: "/bin/sh".into(),
                args: vec!["-c".into(), AGENT.into(), log.display().to_string()],
                env: Vec::new(),
                default_model: "default".into(),
                enabled: true,
                registry: None,
            })
            .unwrap()
    });
    (other, log)
}

/// Picks the fake agent for the open chat.
fn use_fake(fake: &Fake, cx: &mut TestAppContext) {
    fake.act(cx, |ws, _, _| {
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
    });
}

#[gpui_kit::test]
fn several_models_each_get_the_prompt_in_a_worktree_of_their_own(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    commit(fake.folder.path());
    let (other, log) = add_other(&fake, cx);
    fake.act(cx, |ws, _, cx| {
        ws.reload_agents();
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        ws.open.as_mut().unwrap().repository = Some(true);
        let second = ws.agents.iter().find(|a| a.provider == other).unwrap();
        let pick = ModelPick {
            scope: second.provider_scope(),
            model: "default".into(),
            label: "Other model".into(),
        };
        // A model that is not set up fails alone.
        ws.toggle_model_pick(pick, cx);
        ws.toggle_model_pick(
            ModelPick {
                scope: "gone".into(),
                model: "x".into(),
                label: "Gone".into(),
            },
            cx,
        );
        assert_eq!(ws.several_models().unwrap().len(), 3);
    });
    fake.type_message(cx, "compare this");
    fake.act(cx, |ws, w, cx| {
        assert!(ws.send(w, cx));
        // Held while the worktrees are made: a second send does nothing.
        assert!(!ws.send(w, cx));
    });
    let second = |log: &std::path::Path| {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .matches("\"method\":\"session/prompt\"")
            .count()
    };
    fake.wait(cx, |ws| {
        ws.preparing.is_empty() && fake.prompts().len() == 1 && second(&log) == 1
    });
    fake.workspace.read_with(cx, |ws, cx| {
        // The prompt comes back for the one that could not start.
        assert_eq!(ws.composer.read(cx).value().as_ref(), "compare this");
        let notice = ws.notice.clone().unwrap_or_default();
        assert!(notice.contains("Started 2 chats"), "{notice}");
        assert!(notice.contains("Couldn't start Gone"), "{notice}");
        let made = ws
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .filter(|thread| thread.worktree_path.is_some())
            .count();
        assert_eq!(made, 2);
        let left = &ws.multi_models[&fake.thread];
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].scope, "gone");
        assert!(
            ws.engine
                .store()
                .list_items(&fake.thread)
                .unwrap()
                .is_empty()
        );
    });

    // Sending again goes to the one left alone, never to a model that ran.
    fake.act(cx, |ws, w, cx| {
        assert_eq!(ws.several_models().unwrap().len(), 1);
        assert!(ws.send(w, cx));
    });
    fake.wait(cx, |ws| ws.preparing.is_empty());
    assert_eq!(fake.prompts().len(), 1);
    assert_eq!(second(&log), 1);
}

#[gpui_kit::test]
fn a_limit_without_a_reset_time_retries_until_cancelled(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    fake.act(cx, |ws, _, _| {
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
    });
    fake.how("limit");
    fake.type_message(cx, "work");
    fake.act(cx, |ws, w, cx| {
        assert!(ws.send(w, cx));
    });
    let retry = |ws: &Workspace| ws.resumes.get(&fake.thread).map(|r| (r.retry, r.at));
    fake.wait(cx, |ws| {
        retry(ws).is_some_and(|(n, at)| n == 0 && at.is_some())
    });

    // The try comes back without a reset time again: the next wait.
    fake.act(cx, |ws, _, cx| {
        ws.resume_after_limit(&fake.thread, None, cx)
    });
    fake.wait(cx, |ws| {
        retry(ws).is_some_and(|(n, at)| n == 1 && at.is_some())
    });
    assert_eq!(fake.prompts().len(), 2);

    fake.act(cx, |ws, w, cx| {
        ws.cancel_resume(&fake.thread, cx);
        assert_eq!(ws.resumes[&fake.thread].at, None);
        // A message of the user's own replaces the stopped state.
        ws.settings.resume_after_limit = false;
        ws.composer
            .update(cx, |state, cx| state.set_value("go on", w, cx));
        assert!(ws.send(w, cx));
        assert!(!ws.resumes.contains_key(&fake.thread));
    });
    fake.wait(cx, |ws| retry(ws).is_some_and(|(_, at)| at.is_none()));
}

/// Moves the test clock, past every timer of the plan.
fn pass(cx: &mut TestAppContext, minutes: u64) {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(minutes * 60));
    cx.run_until_parked();
}

/// Sends one message that stops on a limit and waits for the plan.
fn stop_on_limit(fake: &Fake, cx: &mut TestAppContext, how: &str) {
    fake.how(how);
    fake.type_message(cx, "work");
    fake.act(cx, |ws, w, cx| assert!(ws.send(w, cx)));
    fake.wait(cx, |ws| {
        fake.idle(ws) && ws.resumes.get(&fake.thread).is_some_and(|r| !r.fired)
    });
}

#[gpui_kit::test]
fn picking_another_agent_or_model_drops_the_planned_resume(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    let (other, log) = add_other(&fake, cx);
    fake.act(cx, |ws, _, _| ws.reload_agents());
    use_fake(&fake, cx);

    stop_on_limit(&fake, cx, "later");
    fake.act(cx, |ws, _, cx| {
        let ix = ws.agents.iter().position(|a| a.provider == other).unwrap();
        ws.select_agent(ix, cx);
        assert!(ws.resumes.is_empty());
    });
    pass(cx, 10);
    assert_eq!(fake.prompts().len(), 1);
    let asked = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(!asked.contains("session/prompt"), "{asked}");

    use_fake(&fake, cx);
    stop_on_limit(&fake, cx, "later");
    fake.act(cx, |ws, _, cx| {
        ws.select_model("another".into(), cx);
        assert!(ws.resumes.is_empty());
    });
    pass(cx, 10);
    assert_eq!(fake.prompts().len(), 2);
}

#[gpui_kit::test]
fn a_planned_resume_fires_once_and_not_after_a_press_or_a_cancel(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);

    // The timer alone.
    stop_on_limit(&fake, cx, "later");
    fake.how("confirm");
    pass(cx, 10);
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    assert!(fake.prompts()[1].contains(crate::workspace::resume::RESUME_PROMPT));

    // Pressed first: the timer of the same plan adds nothing.
    stop_on_limit(&fake, cx, "later");
    fake.how("confirm");
    fake.act(cx, |ws, _, cx| {
        ws.resume_after_limit(&fake.thread, None, cx);
        ws.resume_after_limit(&fake.thread, None, cx);
    });
    fake.wait(cx, |ws| fake.prompts().len() == 4 && fake.idle(ws));
    pass(cx, 10);
    assert_eq!(fake.prompts().len(), 4);

    // Cancelled.
    stop_on_limit(&fake, cx, "later");
    fake.act(cx, |ws, _, cx| ws.cancel_resume(&fake.thread, cx));
    pass(cx, 10);
    assert_eq!(fake.prompts().len(), 5);
}

#[gpui_kit::test]
fn a_provider_that_keeps_naming_a_short_wait_is_not_tried_for_ever(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);
    stop_on_limit(&fake, cx, "soon");
    for tries in 1..=6 {
        fake.act(cx, |ws, _, cx| {
            assert!(ws.resumes[&fake.thread].at.is_some(), "{tries}");
            ws.resume_after_limit(&fake.thread, None, cx)
        });
        fake.wait(cx, |ws| {
            fake.idle(ws)
                && ws
                    .resumes
                    .get(&fake.thread)
                    .is_some_and(|r| !r.fired && r.tries == tries)
        });
    }
    fake.workspace
        .read_with(cx, |ws, _| assert_eq!(ws.resumes[&fake.thread].at, None));
}

#[gpui_kit::test]
fn a_chat_off_screen_resumes_with_its_own_agent_and_a_removed_one_not_at_all(
    cx: &mut TestAppContext,
) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);
    let other_chat = fake.workspace.read_with(cx, |ws, _| {
        let project = ws.open.as_ref().unwrap().project.id.clone();
        ws.engine
            .create_thread(&project, "Elsewhere", Isolation::ProjectRoot)
            .unwrap()
            .id
    });

    stop_on_limit(&fake, cx, "later");
    fake.how("confirm");
    fake.act(cx, |ws, w, cx| {
        ws.reload_projects();
        ws.open_thread(&other_chat, w, cx);
        ws.agent_ix = usize::MAX;
    });
    pass(cx, 10);
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));

    fake.act(cx, |ws, w, cx| ws.open_thread(&fake.thread, w, cx));
    use_fake(&fake, cx);
    stop_on_limit(&fake, cx, "later");
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "and then this".into());
        ws.remove_thread(fake.thread.clone(), false, w, cx);
    });
    fake.wait(cx, |ws| !ws.resumes.contains_key(&fake.thread));
    fake.workspace
        .read_with(cx, |ws, _| assert!(!ws.queue.has(&fake.thread)));
    pass(cx, 10);
    assert_eq!(fake.prompts().len(), 3);
}

#[gpui_kit::test]
fn a_chat_off_screen_keeps_the_modes_it_was_launched_with(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);
    let other_chat = fake.workspace.read_with(cx, |ws, _| {
        let project = ws.open.as_ref().unwrap().project.id.clone();
        ws.engine
            .create_thread(&project, "Elsewhere", Isolation::ProjectRoot)
            .unwrap()
            .id
    });
    fake.how("hang");
    fake.act(cx, |ws, w, cx| {
        ws.set_runtime_mode(RuntimeMode::ApprovalRequired, cx);
        ws.composer
            .update(cx, |state, cx| state.set_value("work", w, cx));
        assert!(ws.send(w, cx));
    });
    fake.wait(cx, |ws| {
        fake.prompts().len() == 1 && ws.live.contains_key(&fake.key)
    });
    fake.act(cx, |ws, w, cx| {
        ws.reload_projects();
        ws.open_thread(&other_chat, w, cx);
        ws.set_runtime_mode(RuntimeMode::FullAccess, cx);
        let generation = ws.live[&fake.key].generation;
        let ask = AgentEvent::PermissionRequest {
            request_id: "ask".into(),
            session_id: "s1".into(),
            tool_call_id: "t".into(),
            title: "Run it".into(),
            options: vec![tempa_acp::PermissionOption {
                id: "yes".into(),
                label: "Yes".into(),
                kind: tempa_acp::PermissionKind::AllowOnce,
            }],
        };
        ws.on_agent_event(&fake.key, generation, ask, cx);
        let live = &ws.live[&fake.key];
        assert_eq!(
            ws.engine.chat_runtime_mode(&fake.thread),
            RuntimeMode::ApprovalRequired
        );
        assert!(live.answered.is_empty(), "answered without the user");

        // Back in that chat the composer shows what it runs with.
        ws.open_thread(&fake.thread, w, cx);
        assert_eq!(ws.runtime_mode, RuntimeMode::ApprovalRequired);
        ws.open_thread(&other_chat, w, cx);
        assert_eq!(ws.runtime_mode, RuntimeMode::FullAccess);
        ws.live[&fake.key].connection.shutdown();
    });
}

#[gpui_kit::test]
fn a_second_press_while_the_next_checkout_is_made_waits_for_it(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    commit(fake.folder.path());
    let first = fake.workspace.read_with(cx, |ws, _| {
        let project = ws.open.as_ref().unwrap().project.id.clone();
        ws.engine
            .create_thread(&project, "Isolated", Isolation::Worktree)
            .unwrap()
    });
    let source = first.id.clone();
    fake.act(cx, |ws, w, cx| {
        ws.reload_projects();
        ws.open_thread(&source, w, cx);
    });
    use_fake(&fake, cx);
    let workdir = first.worktree_path.clone().unwrap();
    std::fs::write(PathBuf::from(&workdir).join("new.txt"), "x").unwrap();

    // While another chat is being created nothing is sent at all.
    fake.type_message(cx, "first task");
    fake.act(cx, |ws, w, cx| {
        ws.creating = true;
        ws.send_chord(w, cx);
        ws.creating = false;
        assert!(ws.preparing.is_empty());
        assert_eq!(ws.composer.read(cx).value().as_ref(), "first task");
    });
    // A file, and a comment, go with the message.
    fake.act(cx, |ws, w, cx| {
        ws.attached_files.push("new.txt".into());
        let comment = crate::review_comment::ReviewComment::on_file("a.rs", "one", 1, 1, "why");
        ws.review_comments
            .update(cx, |list, _| list.push(comment.unwrap()));

        ws.send_chord(w, cx);
        assert!(ws.holding_send());
        assert!(ws.attached_files.is_empty());
        assert!(ws.review_comments.read(cx).is_empty());

        // Every way of sending waits; what is typed stays.
        ws.composer
            .update(cx, |state, cx| state.set_value("typed after", w, cx));
        ws.attached_files.push("new.txt".into());
        ws.composer_enter(false, false, w, cx);
        ws.send_chord(w, cx);
        ws.submit(w, cx);
        ws.steer(w, cx);
        assert!(!ws.send(w, cx));
        assert!(!ws.queue.has(&source));
        assert_eq!(ws.composer.read(cx).value().as_ref(), "typed after");
    });
    fake.wait(cx, |ws| !ws.creating && fake.prompts().len() == 1);
    fake.workspace.read_with(cx, |ws, cx| {
        assert_ne!(ws.open.as_ref().unwrap().thread.id, source);
        assert_eq!(ws.composer.read(cx).value().as_ref(), "typed after");
        // The file of the first checkout is named by its full path.
        let full = PathBuf::from(&workdir).join("new.txt");
        assert_eq!(ws.attached_files, [full.to_string_lossy().into_owned()]);
        assert!(ws.review_comments.read(cx).is_empty());
        assert!(!ws.drafts.contains_key(&source));
    });
    let sent = fake.prompts().remove(0);
    assert!(
        sent.contains("first task") && sent.contains("why"),
        "{sent}"
    );
    assert!(!sent.contains("typed after"), "{sent}");
}

#[gpui_kit::test]
fn the_reply_of_a_sent_message_does_not_follow_to_the_next_chat(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);
    fake.how("say");
    fake.type_message(cx, "question");
    fake.act(cx, |ws, w, cx| assert!(ws.send(w, cx)));
    fake.wait(cx, |ws| {
        fake.idle(ws)
            && ws.open.as_ref().is_some_and(|open| {
                open.items
                    .iter()
                    .any(|item| item.kind == ItemKind::AssistantMessage)
            })
    });
    fake.type_message(cx, "and this");
    fake.act(cx, |ws, w, cx| {
        let answer = ws
            .open
            .as_ref()
            .unwrap()
            .items
            .iter()
            .find_map(tempa_core::ReplyContext::from_source)
            .unwrap();
        ws.reply_draft = Some(crate::workspace::reply::ReplyDraft {
            thread: fake.thread.clone(),
            source: answer,
        });
        ws.send_chord(w, cx);
    });
    fake.wait(cx, |ws| fake.prompts().len() == 2 && !ws.creating);
    fake.workspace.read_with(cx, |ws, cx| {
        assert_ne!(ws.open.as_ref().unwrap().thread.id, fake.thread);
        assert!(ws.current_draft(cx).is_empty());
    });
}

#[gpui_kit::test]
fn the_saved_message_stays_until_the_several_chats_start(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    commit(fake.folder.path());
    let (other, _) = add_other(&fake, cx);
    fake.act(cx, |ws, _, cx| {
        ws.reload_agents();
        ws.settings.recover_composer_drafts = true;
        ws.engine.save_settings(&ws.settings).unwrap();
        ws.open.as_mut().unwrap().repository = Some(true);
        let second = ws.agents.iter().find(|a| a.provider == other).unwrap();
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        let pick = ModelPick {
            scope: second.provider_scope(),
            model: "default".into(),
            label: "Other model".into(),
        };
        ws.toggle_model_pick(pick, cx);
    });
    let saved = |ws: &Workspace| {
        ws.engine
            .store()
            .saved_composer_draft(&fake.thread)
            .unwrap()
    };
    let other_chat = fake.workspace.read_with(cx, |ws, _| {
        let project = ws.open.as_ref().unwrap().project.id.clone();
        ws.engine
            .create_thread(&project, "Elsewhere", Isolation::ProjectRoot)
            .unwrap()
            .id
    });
    fake.type_message(cx, "compare this");
    fake.act(cx, |ws, w, cx| {
        // Picks of another chat do not take this chat's place.
        ws.multi_models.insert(other_chat.clone(), Vec::new());
        // A project not read yet can't tell where the message would go.
        ws.open.as_mut().unwrap().repository = None;
        assert!(!ws.send(w, cx));
        ws.open.as_mut().unwrap().repository = Some(true);

        assert!(ws.send(w, cx));
        // What quitting and switching chats do.
        ws.flush_composer_draft(cx);
        ws.reload_projects();
        ws.open_thread(&other_chat, w, cx);
        assert_eq!(saved(ws).unwrap().text, "compare this");
    });
    fake.wait(cx, |ws| ws.preparing.is_empty());
    fake.workspace.read_with(cx, |ws, _| {
        assert!(saved(ws).is_none());
        assert!(!ws.multi_models.contains_key(&fake.thread));
        assert!(ws.multi_models.contains_key(&other_chat));
    });
}
