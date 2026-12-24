//! The send keys that move on: background start.

use super::prompt_tests::Fake;
use super::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;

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
fn the_other_chord_starts_a_new_chat_in_the_background(cx: &mut TestAppContext) {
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
}
