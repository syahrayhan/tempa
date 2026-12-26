//! The send keys that move on: background start, and send and go to next.

use super::prompt_tests::{AGENT, Fake};
use super::*;
use crate::workspace::drafts::ComposerDraft;
use crate::workspace::multi_model::ModelPick;
use gpui_kit::TestAppContext;
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt as _;
use perihelion_engine::SendShortcut;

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
        send_with_cmd_enter(ws, cx);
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

/// Settings → Send shortcut, applied as the app applies it.
fn send_with_cmd_enter(ws: &mut Workspace, cx: &mut gpui_kit::Context<Workspace>) {
    let mut settings = ws.settings.clone();
    settings.send_shortcut = SendShortcut::CmdEnter;
    ws.apply_settings(settings, cx);
}

/// The key otherwise sends the first queued follow-up.
#[gpui_kit::test]
fn where_mod_enter_sends_shift_steers_with_what_is_typed(cx: &mut TestAppContext) {
    let fake = working_where_mod_enter_sends(cx);
    fake.type_message(cx, "now this");
    fake.press(cx, &primary("shift-enter"));
    fake.workspace.read_with(cx, |ws, _| {
        let waiting = ws.queue.for_thread(&fake.thread);
        let texts: Vec<_> = waiting.map(|item| item.draft.text.as_str()).collect();
        assert_eq!(texts, ["now this", "queued"]);
        assert!(ws.live[&fake.key].stop_requested);
    });
    assert_eq!(fake.typed(cx), "");
}

/// The extra key of macOS sends the first queued one, whatever is typed.
#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn where_mod_enter_sends_control_enter_sends_the_queued_one(cx: &mut TestAppContext) {
    let fake = working_where_mod_enter_sends(cx);
    fake.type_message(cx, "later");
    cx.update_window(fake.frame, |_, window, app| {
        let held = gpui_kit::ModifiersChangedEvent {
            modifiers: gpui_kit::Modifiers::control(),
            capslock: gpui_kit::Capslock::default(),
        };
        window.dispatch_event(gpui_kit::PlatformInput::ModifiersChanged(held), app);
    })
    .unwrap();
    fake.press(cx, "ctrl-enter");
    fake.workspace.read_with(cx, |ws, _| {
        assert!(ws.live[&fake.key].stop_requested);
    });
    assert_eq!(fake.typed(cx), "later");
}

/// A chat with a turn that does not end and one queued message.
fn working_where_mod_enter_sends(cx: &mut TestAppContext) -> Fake {
    let fake = Fake::new(cx);
    cx.update(crate::workspace::init);
    use_fake(&fake, cx);
    fake.how("hang");
    fake.act(cx, |ws, _, cx| {
        send_with_cmd_enter(ws, cx);
        // So Shift, which does the other one, steers.
        ws.settings.queue_follow_ups = true;
    });
    fake.type_message(cx, "work");
    fake.press(cx, &primary("enter"));
    fake.wait(cx, |ws| {
        fake.prompts().len() == 1 && ws.open.as_ref().unwrap().running.is_some()
    });
    fake.act(cx, |ws, _, _| {
        ws.queue.push(fake.thread.clone(), "queued".into());
    });
    fake
}

/// Makes the fake project a Git repository with a commit.
pub(super) fn commit(folder: &std::path::Path) {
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
            .add_custom_provider(perihelion_engine::CustomProviderConfig {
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
    // The follow-up waits for Undo.
    fake.workspace
        .read_with(cx, |ws, _| assert!(ws.queue.has(&fake.thread)));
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
            options: vec![perihelion_acp::PermissionOption {
                id: "yes".into(),
                label: "Yes".into(),
                kind: perihelion_acp::PermissionKind::AllowOnce,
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
            .find_map(perihelion_core::ReplyContext::from_source)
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

#[gpui_kit::test]
fn a_chat_made_for_a_model_is_taken_until_its_message_is_sent(cx: &mut TestAppContext) {
    send_to_two_models_in_plan(false, cx);
}

#[gpui_kit::test]
fn a_mode_picked_in_a_chat_made_for_a_model_is_for_the_next_message(cx: &mut TestAppContext) {
    send_to_two_models_in_plan(true, cx);
}

/// Opens the first new chat while the second is made; `leave` picks Build
/// there and goes back.
fn send_to_two_models_in_plan(leave: bool, cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    commit(fake.folder.path());
    let (other, _) = add_other(&fake, cx);
    fake.act(cx, |ws, _, _| ws.reload_agents());
    use_fake(&fake, cx);
    fake.act(cx, |ws, _, cx| {
        ws.open.as_mut().unwrap().repository = Some(true);
        let second = ws.agents.iter().find(|a| a.provider == other).unwrap();
        let pick = ModelPick {
            scope: second.provider_scope(),
            model: "default".into(),
            label: "Other model".into(),
        };
        ws.toggle_model_pick(pick, cx);
    });
    fake.type_message(cx, "compare this");
    cx.update_window(fake.frame, |_, w, app| {
        fake.workspace.update(app, |ws, cx| {
            ws.set_interaction_mode(InteractionMode::Plan, cx);
            assert!(ws.send(w, cx));
            ws.set_interaction_mode(InteractionMode::Default, cx);
        });
    })
    .unwrap();
    // The first of the two new chats is there, the second is not.
    while fake.workspace.read_with(cx, |ws, _| ws.preparing.len() < 2) {
        assert!(cx.executor().tick());
    }
    let made = fake.workspace.read_with(cx, |ws, _| {
        let made = ws.preparing.iter().find(|id| **id != fake.thread);
        made.unwrap().clone()
    });
    cx.update_window(fake.frame, |_, w, app| {
        fake.workspace.update(app, |ws, cx| {
            ws.reload_projects();
            let project = ws.open.as_ref().unwrap().project.id.clone();
            assert!(ws.projects.iter().any(|entry| {
                let mut threads = entry.threads.iter();
                threads.any(|thread| thread.id == made)
            }));
            assert_ne!(ws.empty_idle_thread(&project), Some(made.clone()));
            // Who opens it sees the agent and the mode the message goes with.
            ws.agent_ix = usize::MAX;
            ws.open_thread(&made, w, cx);
            assert!(!ws.send(w, cx));
            assert_eq!(ws.interaction_mode, InteractionMode::Plan);
            if leave {
                ws.set_interaction_mode(InteractionMode::Default, cx);
                ws.open_thread(&fake.thread, w, cx);
            }
        });
    })
    .unwrap();
    fake.wait(cx, |ws| ws.preparing.is_empty() && ws.last_runs.len() == 2);
    fake.act(cx, |ws, w, cx| {
        if leave {
            ws.open_thread(&made, w, cx);
        }
        let picked = &ws.agents[ws.agent_ix];
        assert_eq!(picked.provider_scope(), ws.last_runs[&made].scope);
        for run in ws.last_runs.values() {
            assert_eq!(run.interaction, InteractionMode::Plan);
        }
    });
}

#[gpui_kit::test]
fn a_new_chat_nothing_went_to_goes_unless_the_user_is_there(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    let (unused, written) = (new_chat(&fake, cx), new_chat(&fake, cx));
    let draft = ComposerDraft {
        text: "mine".into(),
        ..ComposerDraft::default()
    };
    fake.act(cx, |ws, w, cx| {
        ws.drafts.insert(written.clone(), draft);
        for id in [&unused, &written, &fake.thread] {
            ws.drop_unused(id.clone(), w, cx);
        }
    });
    let there = |ws: &Workspace, id: &ThreadId| {
        let thread = ws.engine.store().get_thread(id).unwrap();
        thread.is_some()
    };
    fake.wait(cx, |ws| !there(ws, &unused));
    fake.workspace.read_with(cx, |ws, _| {
        assert!(there(ws, &written) && there(ws, &fake.thread));
    });
}

/// Another chat of the fake project.
fn new_chat(fake: &Fake, cx: &mut TestAppContext) -> ThreadId {
    let id = fake.workspace.read_with(cx, |ws, _| {
        let project = ws.open.as_ref().unwrap().project.id.clone();
        ws.engine
            .create_thread(&project, "Elsewhere", Isolation::ProjectRoot)
            .unwrap()
            .id
    });
    fake.act(cx, |ws, _, _| ws.reload_projects());
    id
}

/// A permission request of the fake chat's running turn.
fn ask(ws: &mut Workspace, key: &str, cx: &mut Context<Workspace>) {
    let generation = ws.live[key].generation;
    let request = AgentEvent::PermissionRequest {
        request_id: "ask".into(),
        session_id: "s1".into(),
        tool_call_id: "t".into(),
        title: "Run it".into(),
        options: vec![perihelion_acp::PermissionOption {
            id: "yes".into(),
            label: "Yes".into(),
            kind: perihelion_acp::PermissionKind::AllowOnce,
        }],
    };
    ws.on_agent_event(key, generation, request, cx);
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_card_that_asks_to_push_names_the_hook_the_push_would_run(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let fake = Fake::new(cx);
    commit(fake.folder.path());
    let hook = fake.folder.path().join(".git/hooks/pre-push");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    use_fake(&fake, cx);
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
    fake.act(cx, |ws, _, cx| {
        let generation = ws.live[&fake.key].generation;
        let request = AgentEvent::PermissionRequest {
            request_id: "push".into(),
            session_id: "s1".into(),
            tool_call_id: "t".into(),
            title: "git push -u origin work".into(),
            options: Vec::new(),
        };
        ws.on_agent_event(&fake.key, generation, request, cx);
    });
    fake.wait(cx, |ws| {
        let card = ws.open.as_ref().unwrap().permission.as_ref();
        card.is_some_and(|card| card.hook == ["Hook file: .git/hooks/pre-push"])
    });
}

#[gpui_kit::test]
fn a_queued_follow_up_runs_in_its_chats_mode_whatever_is_picked_elsewhere(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);
    let other_chat = new_chat(&fake, cx);
    fake.how("hang");
    fake.act(cx, |ws, w, cx| {
        ws.set_runtime_mode(RuntimeMode::ApprovalRequired, cx);
        ws.set_interaction_mode(InteractionMode::Plan, cx);
        ws.composer
            .update(cx, |state, cx| state.set_value("work", w, cx));
        assert!(ws.send(w, cx));
        ws.queue.push(fake.thread.clone(), "and then this".into());
    });
    fake.wait(cx, |ws| {
        fake.prompts().len() == 1 && ws.live.contains_key(&fake.key)
    });
    fake.act(cx, |ws, w, cx| {
        ws.open_thread(&other_chat, w, cx);
        // Full access, here and as the default for new chats.
        ws.set_runtime_mode(RuntimeMode::FullAccess, cx);
        ws.set_interaction_mode(InteractionMode::Default, cx);
        let mut settings = ws.settings.clone();
        settings.runtime_mode = RuntimeMode::FullAccess;
        ws.engine.save_settings(&settings).unwrap();
        ws.apply_settings(settings, cx);
        let generation = ws.live[&fake.key].generation;
        let ended = AgentEvent::PromptFinished {
            session_id: "s1".into(),
            stop_reason: "end_turn".into(),
        };
        ws.on_agent_event(&fake.key, generation, ended, cx);
    });
    fake.act(cx, |ws, w, cx| ws.open_thread(&fake.thread, w, cx));
    fake.wait(cx, |_| fake.prompts().len() == 2);
    let planned = serde_json::to_string(PLAN_PREFIX).unwrap();
    assert!(fake.prompts()[1].contains(planned.trim_matches('"')));
    fake.act(cx, |ws, w, cx| {
        assert_eq!(ws.runtime_mode, RuntimeMode::ApprovalRequired);
        ask(ws, &fake.key, cx);
        assert!(
            ws.live[&fake.key].answered.is_empty(),
            "answered without the user"
        );
        ws.open_thread(&other_chat, w, cx);
        assert_eq!(ws.runtime_mode, RuntimeMode::FullAccess);
        ws.live[&fake.key].connection.shutdown();
    });
}

#[gpui_kit::test]
fn picks_made_while_the_next_draft_is_made_are_the_drafts_alone(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    let (other, _) = add_other(&fake, cx);
    fake.act(cx, |ws, _, _| ws.reload_agents());
    use_fake(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.set_runtime_mode(RuntimeMode::ApprovalRequired, cx);
        ws.composer
            .update(cx, |state, cx| state.set_value("one", w, cx));
        assert!(ws.send(w, cx));
    });
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    fake.how("hang");
    fake.type_message(cx, "two");
    fake.act(cx, |ws, w, cx| {
        ws.send_chord(w, cx);
        assert!(ws.holding_send());

        ws.set_runtime_mode(RuntimeMode::FullAccess, cx);
        ws.set_interaction_mode(InteractionMode::Plan, cx);
        ws.select_option("effort".into(), "high".into(), cx);
        ws.select_model("theirs".into(), cx);
        let ix = ws.agents.iter().position(|a| a.provider == other).unwrap();
        ws.select_agent(ix, cx);
        ws.select_model("mine".into(), cx);
        ws.show_chat_modes();

        assert_eq!(ws.runtime_mode, RuntimeMode::FullAccess);
        assert_eq!(ws.interaction_mode, InteractionMode::Plan);
        assert_eq!(
            ws.engine.chat_runtime_mode(&fake.thread),
            RuntimeMode::ApprovalRequired
        );
        assert_eq!(
            ws.live[&fake.key].mode.interaction,
            InteractionMode::Default
        );
        assert_eq!(ws.interaction_for(&fake.thread), InteractionMode::Default);
    });
    fake.wait(cx, |ws| !ws.creating && fake.prompts().len() == 2);
    fake.act(cx, |ws, _, cx| {
        let new = ws.open.as_ref().unwrap().thread.id.clone();
        assert_ne!(new, fake.thread);
        assert_eq!(ws.agents[ws.agent_ix].provider, other);
        assert_eq!(ws.selected_model.as_deref(), Some("mine"));
        assert_eq!(ws.runtime_mode, RuntimeMode::FullAccess);
        assert_eq!(ws.engine.chat_runtime_mode(&new), RuntimeMode::FullAccess);
        let sent = ws.saved_chat_pick(&fake.thread).unwrap();
        assert_eq!(sent.agent_id, fake.choice.provider_scope());
        assert_eq!(sent.model, None);
        ask(ws, &fake.key, cx);
        assert!(
            ws.live[&fake.key].answered.is_empty(),
            "the sent chat took the next draft's mode"
        );
        ws.live[&fake.key].connection.shutdown();
    });
    for method in ["session/set_model", "session/set_config_option"] {
        assert_eq!(fake.requests(method), Vec::<String>::new());
    }
}

#[gpui_kit::test]
fn picks_for_a_draft_that_cannot_be_made_leave_the_sent_chat_alone(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    let (other, _) = add_other(&fake, cx);
    fake.act(cx, |ws, _, _| ws.reload_agents());
    use_fake(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.select_model("own".into(), cx);
        let fails = |_: &Engine| Err(perihelion_engine::Error::Invalid("full disk".into()));
        ws.create_chat("Couldn't create the chat", fails, w, cx);
        ws.moving_draft = Some(fake.thread.clone());
        assert!(ws.holding_send());
        let ix = ws.agents.iter().position(|a| a.provider == other).unwrap();
        ws.select_agent(ix, cx);
        ws.select_model("theirs".into(), cx);
    });
    fake.wait(cx, |ws| !ws.creating);
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.agents[ws.agent_ix].provider, fake.choice.provider);
        assert_eq!(ws.selected_model.as_deref(), Some("own"));
    });
}

#[gpui_kit::test]
fn a_failed_message_stays_with_its_chat_while_the_next_draft_is_made(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.settings.recover_composer_drafts = true;
        ws.engine.save_settings(&ws.settings).unwrap();
        ws.creating = true;
        ws.moving_draft = Some(fake.thread.clone());
        let lost = ComposerDraft {
            text: "lost".into(),
            ..ComposerDraft::default()
        };
        ws.recover_draft(&fake.thread, lost, w, cx);
        assert_eq!(ws.composer.read(cx).value().as_ref(), "");
        assert_eq!(ws.spare_drafts[&fake.thread][0].text, "lost");
        let saved = ws.engine.store().spare_composer_drafts(&fake.thread);
        assert_eq!(saved.unwrap().len(), 1);

        // Nor does a queued follow-up leave with the next draft's picks.
        ws.queue.push(fake.thread.clone(), "queued".into());
        ws.dispatch_queued(w, cx);
        assert!(ws.queue.has(&fake.thread));
        assert!(ws.preparing.is_empty());
    });
}

#[gpui_kit::test]
fn a_chat_off_screen_resumes_in_its_own_plan_mode(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);
    let other_chat = new_chat(&fake, cx);
    fake.act(cx, |ws, _, cx| {
        ws.set_interaction_mode(InteractionMode::Plan, cx)
    });
    stop_on_limit(&fake, cx, "later");
    fake.how("confirm");
    fake.act(cx, |ws, w, cx| {
        ws.open_thread(&other_chat, w, cx);
        ws.set_interaction_mode(InteractionMode::Default, cx);
    });
    pass(cx, 10);
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    let planned = serde_json::to_string(PLAN_PREFIX).unwrap();
    for prompt in fake.prompts() {
        assert!(prompt.contains(planned.trim_matches('"')), "{prompt}");
    }
}

#[gpui_kit::test]
fn removing_a_project_drops_what_waited_in_its_chats(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);
    stop_on_limit(&fake, cx, "later");
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "and then this".into());
        ws.multi_models.insert(fake.thread.clone(), Vec::new());
        let project = ws.open.as_ref().unwrap().project.id.clone();
        ws.remove_project(project, w, cx);
        assert!(ws.resumes.is_empty());
        assert!(ws.last_runs.is_empty());
        assert!(ws.multi_models.is_empty());
        assert!(!ws.queue.has(&fake.thread));
    });
    pass(cx, 10);
    assert_eq!(fake.prompts().len(), 1);
}

#[gpui_kit::test]
fn undoing_an_archive_brings_the_queued_follow_ups_back(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "later".into());
        ws.queue.pause(fake.thread.clone());
        ws.remove_thread(fake.thread.clone(), false, w, cx);
    });
    fake.wait(cx, |ws| ws.undo.pending());
    fake.act(cx, |ws, w, cx| {
        ws.undo_last(w, cx);
        assert_eq!(ws.open.as_ref().unwrap().thread.id, fake.thread);
        assert!(ws.queue.has(&fake.thread));
        // A deleted chat's follow-ups go with it.
        ws.remove_thread(fake.thread.clone(), true, w, cx);
    });
    fake.wait(cx, |ws| ws.listed(&fake.thread).is_none());
    fake.workspace.read_with(cx, |ws, _| {
        assert!(!ws.queue.has(&fake.thread));
        let open = ws.open.as_ref().map(|open| &open.thread.id);
        assert_ne!(open, Some(&fake.thread));
    });
}

#[gpui_kit::test]
fn a_resume_that_cannot_start_offers_it_again(cx: &mut TestAppContext) {
    for how in ["no program", "no session"] {
        let fake = Fake::new(cx);
        use_fake(&fake, cx);
        stop_on_limit(&fake, cx, "later");
        fake.act(cx, |ws, _, _| {
            ws.queue.push(fake.thread.clone(), "and then this".into());
            ws.live.remove(&fake.key).unwrap().connection.shutdown();
            if how == "no session" {
                fake.how("nosession");
            } else {
                let ix = ws.agent_ix;
                ws.agents[ix].launch.program = "/no/such/program".into();
            }
        });
        pass(cx, 10);
        fake.wait(cx, |ws| {
            fake.idle(ws)
                && ws
                    .resumes
                    .get(&fake.thread)
                    .is_some_and(|r| !r.fired && r.at.is_none())
        });
        fake.workspace.read_with(cx, |ws, cx| {
            assert!(ws.queue.has(&fake.thread), "{how}");
            assert!(ws.queue.is_paused(&fake.thread), "{how}");
            assert!(ws.current_draft(cx).is_empty(), "{how}");
            assert!(!ws.spare_drafts.contains_key(&fake.thread), "{how}");
        });
        assert_eq!(fake.prompts().len(), 1, "{how}");
    }
}

/// Picks two models for the fake project's new chat, with drafts kept.
fn two_models(fake: &Fake, cx: &mut TestAppContext) {
    commit(fake.folder.path());
    let (other, _) = add_other(fake, cx);
    fake.act(cx, |ws, _, _| {
        ws.reload_agents();
        ws.settings.recover_composer_drafts = true;
        ws.engine.save_settings(&ws.settings).unwrap();
    });
    use_fake(fake, cx);
    fake.act(cx, |ws, _, cx| {
        ws.open.as_mut().unwrap().repository = Some(true);
        let second = ws.agents.iter().find(|a| a.provider == other).unwrap();
        let pick = ModelPick {
            scope: second.provider_scope(),
            model: "default".into(),
            label: "Other model".into(),
        };
        ws.toggle_model_pick(pick, cx);
    });
}

#[gpui_kit::test]
fn a_message_on_its_way_is_not_put_back_into_the_composer(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    two_models(&fake, cx);
    let other_chat = new_chat(&fake, cx);
    fake.type_message(cx, "compare this");
    fake.act(cx, |ws, w, cx| {
        assert!(ws.send(w, cx));
        ws.open_thread(&other_chat, w, cx);
        ws.open_thread(&fake.thread, w, cx);
        assert_eq!(ws.composer.read(cx).value().as_ref(), "");
    });
    fake.wait(cx, |ws| ws.preparing.is_empty());
}

#[gpui_kit::test]
fn leaving_while_the_worktrees_are_made_asks_first(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    two_models(&fake, cx);
    fake.type_message(cx, "compare this");
    fake.act(cx, |ws, w, cx| {
        ws.settings.recover_composer_drafts = false;
        ws.settings.quit_shortcut = perihelion_engine::QuitShortcut::Direct;
        assert!(ws.may_close(w, cx));
        assert!(ws.send(w, cx));
        assert!(!ws.may_close(w, cx));
        w.close_all_dialogs(cx);
        ws.quit_pressed(w, cx);
    });
    cx.update_window(fake.frame, |_, window, app| {
        assert!(window.has_active_dialog(app), "quit without asking");
    })
    .unwrap();
    fake.wait(cx, |ws| ws.preparing.is_empty());
}

#[gpui_kit::test]
fn a_goal_is_not_resumed_into_a_turn_that_is_stopping(cx: &mut TestAppContext) {
    let fake = working_where_mod_enter_sends(cx);
    fake.act(cx, |ws, w, cx| {
        ws.goals.insert(
            fake.thread.clone(),
            crate::workspace::checks::Goal {
                text: "ship it".into(),
                round: 0,
                paused: false,
            },
        );
        ws.start_goal("pause", w, cx);
        assert!(ws.live[&fake.key].stop_requested);
        let waiting = ws.queue.for_thread(&fake.thread).count();
        ws.start_goal("resume", w, cx);
        assert!(ws.goals[&fake.thread].paused);
        assert_eq!(ws.queue.for_thread(&fake.thread).count(), waiting);
        assert_eq!(ws.composer.read(cx).value(), "/goal resume");
    });
}

#[gpui_kit::test]
fn a_prediction_belongs_to_its_session_and_turn(cx: &mut TestAppContext) {
    use crate::workspace::next_prompt::PLACEHOLDER;
    let fake = working_where_mod_enter_sends(cx);
    fake.wait(cx, |ws| ws.live[&fake.key].native.is_some());
    let suggest = |session: Option<&str>, cx: &mut TestAppContext| {
        fake.act(cx, |ws, _, cx| {
            let live = &ws.live[&fake.key];
            let (generation, native) = (live.generation, live.native.clone().unwrap());
            let event = AgentEvent::PromptSuggested {
                session_id: session.map_or(native, str::to_owned),
                text: Some("run\nthe tests".into()),
            };
            ws.on_agent_event(&fake.key, generation, event, cx);
        });
    };
    let hint = |cx: &mut TestAppContext| {
        cx.update_window(fake.frame, |_, window, app| window.render_frame(app))
            .unwrap();
        fake.workspace.read_with(cx, |ws, _| {
            let shown = ws.next_prompt.shown.clone();
            shown.map_or(PLACEHOLDER.into(), |hint| hint.to_string())
        })
    };
    // Made while a turn runs, it answers the turn before that one.
    suggest(None, cx);
    // The fake never ends this turn, so the test does.
    fake.act(cx, |ws, _, cx| {
        ws.queue.clear();
        let live = &ws.live[&fake.key];
        let (generation, native) = (live.generation, live.native.clone().unwrap());
        let event = AgentEvent::PromptFinished {
            session_id: native,
            stop_reason: "end_turn".into(),
        };
        ws.on_agent_event(&fake.key, generation, event, cx);
    });
    fake.wait(cx, |ws| ws.live[&fake.key].recorder.is_none());
    assert_eq!(hint(cx), PLACEHOLDER);
    suggest(Some("another session"), cx);
    assert_eq!(hint(cx), PLACEHOLDER);

    suggest(None, cx);
    assert_eq!(hint(cx), "run the tests  (Tab)");
    for key in ["tab", "right"] {
        suggest(None, cx);
        fake.type_message(cx, "");
        fake.press(cx, key);
        assert_eq!(fake.typed(cx), "run\nthe tests");
        assert_eq!(hint(cx), PLACEHOLDER);
    }
    // The open stash list has the keys.
    fake.type_message(cx, "");
    suggest(None, cx);
    fake.act(cx, |ws, _, _| ws.stash.list = vec![Default::default(); 2]);
    fake.press(cx, &primary("s"));
    fake.press(cx, "tab");
    assert!(!fake.typed(cx).contains("run"));
    fake.act(cx, |ws, _, _| ws.stash.list.clear());
    fake.type_message(cx, "");
    suggest(None, cx);
    fake.press(cx, "escape");
    assert_eq!(hint(cx), PLACEHOLDER);
    assert_eq!(fake.typed(cx), "");
    // Turned off, nothing is offered.
    suggest(None, cx);
    fake.act(cx, |ws, _, _| ws.settings.suggest_next_prompt = false);
    assert_eq!(hint(cx), PLACEHOLDER);
    // Its agent gone, it is forgotten and does not come back.
    fake.act(cx, |ws, _, _| ws.settings.suggest_next_prompt = true);
    assert_eq!(hint(cx), "run the tests  (Tab)");
    let agent = fake.workspace.read_with(cx, |ws, _| ws.agent_ix);
    fake.act(cx, |ws, _, _| ws.agent_ix = usize::MAX);
    assert_eq!(hint(cx), PLACEHOLDER);
    fake.act(cx, |ws, _, _| ws.agent_ix = agent);
    assert_eq!(hint(cx), PLACEHOLDER);
    suggest(None, cx);
    fake.act(cx, |ws, _, _| {
        ws.live.remove(&fake.key);
    });
    assert_eq!(hint(cx), PLACEHOLDER);
}

#[gpui_kit::test]
fn a_chip_alone_is_sent_queued_and_edited(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);
    let other = fake.workspace.read_with(cx, |ws, _| {
        let project = ws.open.as_ref().unwrap().project.id.clone();
        ws.engine
            .create_thread(&project, "Flaky test", Isolation::ProjectRoot)
            .unwrap()
            .id
    });
    fake.act(cx, |ws, w, cx| {
        ws.settings.share_chats_with_agents = true;
        assert!(ws.reference_chat(&other, cx));
        // Turned off after the pick: the agent is not told to read it.
        ws.settings.share_chats_with_agents = false;
        assert!(ws.send(w, cx));
        assert!(ws.attached_references.is_empty());
    });
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    let prompt = fake.prompts().remove(0);
    assert!(prompt.contains(other.as_str()), "{prompt}");
    assert!(!prompt.contains("read_chat"), "{prompt}");
    let sent = fake.workspace.read_with(cx, |ws, _| {
        let items = &ws.open.as_ref().unwrap().items;
        items
            .iter()
            .find(|item| item.kind == ItemKind::UserMessage)
            .unwrap()
            .clone()
    });
    assert_eq!(super::super::util::title_from(&sent.text), "Flaky test");
    cx.update_window(fake.frame, |_, w, app| {
        w.render_frame(app);
        let chip = SharedString::from(format!("chat-chip-{}-0", sent.id));
        assert!(w.try_find(chip).is_some(), "the bubble shows the chip");
    })
    .unwrap();

    // Editing what was sent brings the chip back, not the block of text.
    fake.act(cx, |ws, w, cx| {
        ws.put_back_in_composer(&sent.text, w, cx);
        assert_eq!(ws.composer.read(cx).value(), "");
        assert_eq!(ws.attached_references.len(), 1);
        ws.settings.queue_follow_ups = true;
        ws.open.as_mut().unwrap().running = Some("turn".into());
        assert!(ws.send(w, cx));
        let queued = ws.queue.for_thread(&fake.thread).next().unwrap();
        assert_eq!(queued.preview(), "Flaky test");
        let id = queued.id;
        ws.edit_queued(id, w, cx);
        assert_eq!(ws.attached_references.len(), 1);
        assert!(!ws.queue.has(&fake.thread));
    });
}

#[gpui_kit::test]
fn a_rewind_says_which_chip_could_not_come_back(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        let project = ws.open.as_ref().unwrap().project.id.clone();
        let other = |title| {
            (ws.engine)
                .create_thread(&project, title, Isolation::ProjectRoot)
                .unwrap()
                .id
        };
        let (stays, goes) = (other("Stays"), other("Goes"));
        ws.settings.share_chats_with_agents = true;
        assert!(ws.reference_chat(&stays, cx) && ws.reference_chat(&goes, cx));
        assert!(ws.send(w, cx));
        ws.engine.delete_thread(&goes, false).unwrap();
    });
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    fake.act(cx, |ws, w, cx| {
        let sent = (ws.open.as_ref().unwrap().items.iter())
            .find(|item| item.kind == ItemKind::UserMessage)
            .unwrap()
            .id
            .clone();
        ws.rewind_to(&sent, false, w, cx);
        assert_eq!(ws.attached_references.len(), 1);
        assert_eq!(
            ws.notice.as_deref(),
            Some(
                "Rewound 1 turn. Edit the message and send it again. \
                 A referenced thread was removed, so it was left out of the message."
            )
        );
    });
}

/// Cites "use a cache" in the composer as a draft restored after a restart holds
/// it: attached, with no quote made in this run.
fn restored_cite(ws: &mut Workspace, w: &mut Window, cx: &mut Context<Workspace>) -> &'static str {
    ws.attached_references = vec![crate::workspace::references::ChatReference::cite(
        ws.open.as_ref().unwrap().thread.id.clone(),
        crate::workspace::cite::Citation {
            id: "assistant-quote-1a2b3c4d".into(),
            message: ItemId::generate(),
            text: "use a cache".into(),
            comment: String::new(),
        },
    )];
    let text = "drop [assistant-quote-1a2b3c4d]";
    ws.composer
        .update(cx, |state, cx| state.set_value(text, w, cx));
    text
}

#[gpui_kit::test]
fn a_quote_in_the_plan_notes_goes_to_the_build_thread(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        restored_cite(ws, w, cx);
        ws.approve_plan_in_new_thread(w, cx);
        // The new chat's agent has no account here, so the message waits unsent.
        assert_eq!(ws.open.as_ref().unwrap().thread.title, "Chat (build)");
        let prompt = ws.current_draft(cx).prompt();
        assert!(prompt.contains("use a cache"), "{prompt}");
    });
}

#[gpui_kit::test]
fn a_quote_is_written_out_for_a_box_without_chips(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    use_fake(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        let text = restored_cite(ws, w, cx);
        ws.open_compare_bar(text, w, cx);
        assert_eq!(
            ws.compare_input.read(cx).value().as_ref(),
            "drop use a cache"
        );
        assert!(ws.attached_references.is_empty());
        // A side question goes to another chat too.
        let text = restored_cite(ws, w, cx);
        ws.slash_btw(text, w, cx);
        assert!(ws.attached_references.is_empty());
        let text = restored_cite(ws, w, cx);
        ws.run_slash(SlashCommand::Remember, text, w, cx);
        assert!(ws.attached_references.is_empty());
    });
    cx.run_until_parked();
    fake.act(cx, |ws, _, _| {
        let open = ws.open.as_ref().unwrap();
        let kept = ws.engine.memories(&open.project.id, &open.workdir).unwrap();
        let kept: Vec<_> = kept.iter().map(|memory| memory.text.as_str()).collect();
        assert_eq!(kept, ["drop use a cache"]);
    });
    fake.wait(cx, |_| !fake.prompts().is_empty());
    let prompts = fake.prompts();
    assert!(prompts[0].contains("drop use a cache"), "{}", prompts[0]);
}
