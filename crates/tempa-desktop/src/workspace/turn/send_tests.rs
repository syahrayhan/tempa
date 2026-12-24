//! The send keys that move on: background start, and send and go to next.

use super::prompt_tests::Fake;
use super::*;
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
