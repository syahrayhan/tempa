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

#[gpui_kit::test]
fn several_models_each_get_the_prompt_in_a_worktree_of_their_own(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    commit(fake.folder.path());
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
        assert!(
            ws.engine
                .store()
                .list_items(&fake.thread)
                .unwrap()
                .is_empty()
        );
    });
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
