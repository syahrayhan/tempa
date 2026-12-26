//! An agent's question, from the request to the answer, in the window.

use super::prompt_tests::Fake;
use super::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;

/// Asks on its first prompt and ends the turn once it is answered.
const ASKS: &str = r#"while IFS= read -r line; do
printf '%s\n' "$line" >> "$0"
id=${line#*\"id\":}; id=${id%%[!0-9]*}
reply() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$1"; }
case "$line" in
*'"method":"initialize"'*) reply '"result":{"protocolVersion":1,"agentCapabilities":{}}' ;;
*'"method":"session/new"'*) reply '"result":{"sessionId":"s1"}' ;;
*'"method":"session/prompt"'*) turn=$id
  printf '%s\n' '{"jsonrpc":"2.0","id":99,"method":"elicitation/create","params":{"sessionId":"s1","mode":"form","message":"Pick","requestedSchema":{"type":"object","properties":{"store":{"type":"string","title":"Store","oneOf":[{"const":"r","title":"Redis"},{"const":"s","title":"SQLite"}]},"why":{"type":"string","title":"Why"}},"required":["store"]}}}' ;;
*'"id":99,'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$turn" ;;
*'"method":"session/cancel"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"cancelled"}}\n' "$turn" ;;
esac
done"#;

/// A chat whose agent has just asked.
fn asked(cx: &mut TestAppContext) -> Fake {
    asked_by(cx, ASKS)
}

fn asked_by(cx: &mut TestAppContext, agent: &str) -> Fake {
    let fake = Fake::with_agent(cx, agent);
    cx.update(crate::workspace::init);
    let target = TurnTarget {
        thread_id: fake.thread.clone(),
        workdir: fake.folder.path().into(),
        model: None,
        options: Vec::new(),
    };
    let choice = fake.choice.clone();
    fake.act(cx, |ws, w, cx| {
        // Sent from the composer, as a user does.
        ws.composer.update(cx, |composer, cx| composer.focus(w, cx));
        let message = TurnMessage::Typed("go".into());
        assert!(ws.launch_turn(target, choice, message, Vec::new(), w, cx));
    });
    fake.wait(cx, |ws| !ws.cards.is_empty());
    fake
}

fn click(fake: &Fake, cx: &mut TestAppContext, id: &'static str) {
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        window.click(id, app);
    })
    .unwrap();
    cx.run_until_parked();
}

fn question_item(ws: &Workspace) -> &Item {
    let items = &ws.open.as_ref().unwrap().items;
    items
        .iter()
        .find(|item| item.kind == ItemKind::Question)
        .expect("a question item")
}

#[gpui_kit::test]
fn a_pick_goes_on_and_the_answers_are_sent_once(cx: &mut TestAppContext) {
    let fake = asked(cx);
    click(&fake, cx, "question-option-0");
    // One choice goes on by itself to the second question.
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    assert!(fake.answers().is_empty(), "no answer before Submit");
    click(&fake, cx, "question-submit");
    fake.wait(cx, |ws| ws.cards.is_empty() && fake.idle(ws));
    fake.act(cx, |ws, _, _| {
        let item = question_item(ws);
        assert!(item.text.starts_with("Answered questions"), "{}", item.text);
        assert!(item.text.contains("Answer: Redis"), "{}", item.text);
    });
    let sent = fake.answers();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("\"store\":\"r\""), "{sent:?}");
}

#[gpui_kit::test]
fn typed_words_of_a_stopped_question_move_to_the_composer(cx: &mut TestAppContext) {
    let fake = asked(cx);
    click(&fake, cx, "question-option-1");
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        window.input("because it is here", app);
    })
    .unwrap();
    cx.run_until_parked();
    fake.act(cx, |ws, _, cx| ws.stop_turn(cx));
    fake.wait(cx, |ws| ws.cards.is_empty() && fake.idle(ws));
    cx.run_until_parked();
    fake.act(cx, |ws, _, cx| {
        assert_eq!(ws.composer.read(cx).value().as_ref(), "because it is here");
        let item = question_item(ws);
        assert!(
            item.text.starts_with("Question not answered"),
            "{}",
            item.text
        );
    });
}

#[gpui_kit::test]
fn a_message_from_a_terminal_answers_the_question_the_chat_waits_on(cx: &mut TestAppContext) {
    let schema = r#"{"type":"object","properties":{"store":{"type":"string","title":"Store","oneOf":[{"const":"r","title":"Redis"},{"const":"s","title":"SQLite"}]}},"required":["store"]}"#;
    let fake = asked_by(cx, &asks(schema));
    fake.act(cx, |ws, _, cx| {
        let id = fake.thread.to_string();
        let fresh = ws.cli_send(id.clone(), "Redis", true, cx).unwrap_err();
        assert!(fresh.contains("--fresh"), "{fresh}");
        let done = ws.cli_send(id, "Redis", false, cx).unwrap();
        assert_eq!(done["delivery"], "answered");
        assert!(ws.engine.pending_agent_requests().unwrap().is_empty());
    });
    fake.wait(cx, |ws| ws.cards.is_empty() && fake.idle(ws));
    let sent = fake.answers();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("\"store\":\"r\""), "{sent:?}");
}

/// Asks to open a link and ends the turn once that is settled.
const ASKS_LINK: &str = r#"while IFS= read -r line; do
printf '%s\n' "$line" >> "$0"
id=${line#*\"id\":}; id=${id%%[!0-9]*}
reply() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$1"; }
case "$line" in
*'"method":"initialize"'*) reply '"result":{"protocolVersion":1,"agentCapabilities":{}}' ;;
*'"method":"session/new"'*) reply '"result":{"sessionId":"s1"}' ;;
*'"method":"session/prompt"'*) turn=$id
  printf '%s\n' '{"jsonrpc":"2.0","id":99,"method":"elicitation/create","params":{"sessionId":"s1","mode":"url","message":"Sign in","url":"https://tracker.example.com/authorize?state=1","elicitationId":"v1"}}' ;;
*'"id":99,'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$turn" ;;
esac
done"#;

#[gpui_kit::test]
fn a_link_opens_only_on_a_press(cx: &mut TestAppContext) {
    let fake = asked_by(cx, ASKS_LINK);
    cx.update_window(fake.frame, |_, window, app| window.render_frame(app))
        .unwrap();
    assert_eq!(cx.opened_url(), None);
    click(&fake, cx, "question-open-link");
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://tracker.example.com/authorize?state=1")
    );
    assert!(fake.answers().is_empty(), "opening is not answering");
    click(&fake, cx, "question-done");
    fake.wait(cx, |ws| ws.cards.is_empty() && fake.idle(ws));
    let sent = fake.answers();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("\"action\":\"accept\""), "{sent:?}");
}

#[gpui_kit::test]
fn a_pasted_file_goes_with_the_answer_and_is_kept(cx: &mut TestAppContext) {
    let fake = asked(cx);
    click(&fake, cx, "question-option-0");
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    let file = fake.folder.path().join("limits.txt");
    std::fs::write(&file, "10 a second").unwrap();
    let paths = gpui_kit::ExternalPaths(vec![file.clone()].into());
    cx.write_to_clipboard(gpui_kit::ClipboardItem {
        entries: vec![gpui_kit::ClipboardEntry::ExternalPaths(paths)],
    });
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        window.press(
            if cfg!(target_os = "macos") {
                "cmd-v"
            } else {
                "ctrl-v"
            },
            app,
        );
    })
    .unwrap();
    fake.wait(cx, |ws| ws.cards.len() == 1);
    cx.run_until_parked();
    click(&fake, cx, "question-submit");
    fake.wait(cx, |ws| ws.cards.is_empty() && fake.idle(ws));
    let sent = fake.answers();
    assert!(sent[0].contains("Attached file"), "{sent:?}");
    fake.act(cx, |ws, _, _| {
        let record = perihelion_engine::QuestionRecord::of(question_item(ws)).unwrap();
        let kept = &record.entries[1].files[0];
        assert_ne!(kept, &file);
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "10 a second");
    });

    // The history opens the kept file, and says when it is gone.
    let mut found = None;
    fake.act(cx, |ws, _, cx| {
        let item = question_item(ws).clone();
        let record = perihelion_engine::QuestionRecord::of(&item).unwrap();
        ws.open.as_mut().unwrap().expanded.insert(item.id.clone());
        cx.notify();
        let chip = gpui_kit::SharedString::from(format!("answer-file-{}-1-0", item.id));
        found = Some((chip, record.entries[1].files[0].clone()));
    });
    let (chip, kept) = found.unwrap();
    let open = |cx: &mut TestAppContext| {
        cx.update_window(fake.frame, |_, window, app| {
            window.render_frame(app);
            window.click(chip.clone(), app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(fake.frame, |_, window, app| {
            window.render_frame(app);
            let error = window.try_find("attachment-preview-error").is_some();
            window.click("close-attachment-preview", app);
            error
        })
        .unwrap()
    };
    assert!(!open(cx), "the kept file opens");
    cx.run_until_parked();
    std::fs::remove_file(kept).unwrap();
    assert!(open(cx), "a gone file says so");

    // A picture opens in the viewer of pictures.
    let shot = fake.folder.path().join("shot.png");
    image::RgbaImage::new(2, 2).save(&shot).unwrap();
    fake.act(cx, |ws, window, cx| {
        let item = question_item(ws).clone();
        ws.open_answer_file(&item.id, item.created_at, shot, window, cx);
    });
    cx.run_until_parked();
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        assert!(window.find("attachment-preview-image").visible());
    })
    .unwrap();
}

/// An agent that asks `schema` on its first prompt.
fn asks(schema: &str) -> String {
    let start = ASKS.find("\"requestedSchema\":").unwrap() + "\"requestedSchema\":".len();
    let end = start + ASKS[start..].find("}}' ;;").unwrap();
    format!("{}{schema}{}", &ASKS[..start], &ASKS[end..])
}

/// One key press, as it comes from the keyboard.
fn press(fake: &Fake, cx: &mut TestAppContext, key: &str) {
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        window.press(key, app);
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_digit_typed_for_the_composer_does_not_answer(cx: &mut TestAppContext) {
    let fake = asked_by(
        cx,
        &asks(
            r#"{"type":"object","properties":{"ok":{"type":"boolean","title":"Delete the database?"}},"required":["ok"]}"#,
        ),
    );
    for key in ["1", "enter", "space", "2"] {
        press(&fake, cx, key);
    }
    assert!(fake.answers().is_empty(), "{:?}", fake.answers());
    fake.act(cx, |ws, _, _| assert_eq!(ws.cards.len(), 1));
    // An arrow key is meant for the card.
    press(&fake, cx, "down");
    press(&fake, cx, "1");
    fake.wait(cx, |ws| ws.cards.is_empty() && fake.idle(ws));
    assert!(fake.answers()[0].contains("\"ok\":true"));
}

#[gpui_kit::test]
fn enter_does_not_send_an_untouched_form(cx: &mut TestAppContext) {
    let fake = asked_by(
        cx,
        &asks(
            r#"{"type":"object","properties":{"question_0":{"type":"string","oneOf":[{"const":"r","title":"Redis"}]},"question_0_custom":{"type":"string","title":"Other"}}}"#,
        ),
    );
    press(&fake, cx, "enter");
    assert!(fake.answers().is_empty(), "{:?}", fake.answers());
    fake.act(cx, |ws, _, _| assert_eq!(ws.cards.len(), 1));
    // Submit itself may send it: nothing in it is required.
    click(&fake, cx, "question-submit");
    fake.wait(cx, |ws| ws.cards.is_empty() && fake.idle(ws));
    assert!(fake.answers()[0].contains("\"content\":{}"));
}

/// Types `keys` and Enter as someone does whose message the card cut in two.
fn no_answer_at_the_first_enter(cx: &mut TestAppContext, kind: &str, keys: &[&str], answer: &str) {
    let schema = format!(
        r#"{{"type":"object","properties":{{"n":{{"type":"{kind}","title":"How many to delete?"}}}},"required":["n"]}}"#
    );
    let fake = asked_by(cx, &asks(&schema));
    let note = |cx: &mut TestAppContext| {
        let mut note = None;
        fake.act(cx, |ws, _, cx| note = ws.cards[0].view.read(cx).note());
        note
    };
    press(&fake, cx, "enter");
    assert_eq!(note(cx), None, "nothing to send yet");
    for key in keys {
        press(&fake, cx, key);
    }
    press(&fake, cx, "enter");
    assert!(note(cx).is_some());
    assert!(fake.answers().is_empty(), "{:?}", fake.answers());
    // The card says what the next Enter does, and nothing typed is lost.
    press(&fake, cx, "enter");
    fake.wait(cx, |ws| ws.cards.is_empty() && fake.idle(ws));
    assert!(fake.answers()[0].contains(answer), "{:?}", fake.answers());
}

#[gpui_kit::test]
fn the_end_of_a_message_typed_into_a_new_card_is_no_answer(cx: &mut TestAppContext) {
    no_answer_at_the_first_enter(cx, "string", &["t", "h", "e"], "\"n\":\"the\"");
}

#[gpui_kit::test]
fn a_number_typed_into_a_new_card_is_no_answer(cx: &mut TestAppContext) {
    no_answer_at_the_first_enter(cx, "integer", &["1"], "\"n\":1");
}

#[gpui_kit::test]
fn a_question_the_turn_lets_go_of_is_still_answered(cx: &mut TestAppContext) {
    let fake = asked(cx);
    fake.act(cx, |ws, _, cx| {
        let key = ws.live.keys().next().unwrap().clone();
        ws.live.get_mut(&key).unwrap().recorder = None;
        ws.sync_questions(&key, cx);
        assert!(ws.cards.is_empty());
    });
    fake.wait(cx, |_| !fake.answers().is_empty());
    assert!(fake.answers()[0].contains("\"action\":\"cancel\""));
}

/// Goes on to the second question, the one that takes files.
fn to_the_typed_question(fake: &Fake, cx: &mut TestAppContext) {
    click(fake, cx, "question-option-0");
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_folder_is_refused_in_words(cx: &mut TestAppContext) {
    let fake = asked(cx);
    to_the_typed_question(&fake, cx);
    let paths = gpui_kit::ExternalPaths(vec![fake.folder.path().to_owned()].into());
    cx.write_to_clipboard(gpui_kit::ClipboardItem {
        entries: vec![gpui_kit::ClipboardEntry::ExternalPaths(paths)],
    });
    press(
        &fake,
        cx,
        if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        },
    );
    fake.wait(cx, |ws| ws.cards.len() == 1);
    cx.run_until_parked();
    fake.act(cx, |ws, _, cx| {
        let card = ws.cards[0].view.read(cx);
        assert_eq!(card.attached().count(), 0);
        assert!(card.note().is_some_and(|note| note.contains("folder")));
    });
}

#[gpui_kit::test]
fn a_file_dropped_beside_a_card_stays_out_of_the_hidden_draft(cx: &mut TestAppContext) {
    use gpui_kit::{FileDropEvent, PlatformInput};
    let fake = asked(cx);
    let file = fake.folder.path().join("limits.txt");
    std::fs::write(&file, "10 a second").unwrap();
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        // Beside the card.
        let position = window.find("question-stop").bounds().center();
        let paths = gpui_kit::ExternalPaths(vec![file.clone()].into());
        for event in [
            FileDropEvent::Entered { position, paths },
            FileDropEvent::Submit { position },
        ] {
            let _ = window.dispatch_event(PlatformInput::FileDrop(event), app);
        }
    })
    .unwrap();
    cx.run_until_parked();
    fake.act(cx, |ws, _, cx| {
        assert!(ws.attached_files.is_empty(), "{:?}", ws.attached_files);
        let note = ws.cards[0].view.read(cx).note();
        assert_eq!(note, Some("This question takes no files."));
    });
}

#[gpui_kit::test]
fn a_link_the_agent_finishes_unopened_is_recorded_as_its_doing(cx: &mut TestAppContext) {
    let agent = ASKS_LINK.replace(
        r#""elicitationId":"v1"}}' ;;"#,
        r#""elicitationId":"v1"}}'
  printf '%s\n' '{"jsonrpc":"2.0","method":"elicitation/complete","params":{"elicitationId":"v1"}}' ;;"#,
    );
    let fake = Fake::with_agent(cx, &agent);
    cx.update(crate::workspace::init);
    let target = TurnTarget {
        thread_id: fake.thread.clone(),
        workdir: fake.folder.path().into(),
        model: None,
        options: Vec::new(),
    };
    let choice = fake.choice.clone();
    fake.act(cx, |ws, w, cx| {
        let message = TurnMessage::Typed("go".into());
        assert!(ws.launch_turn(target, choice, message, Vec::new(), w, cx));
    });
    fake.wait(cx, |ws| !fake.answers().is_empty() && fake.idle(ws));
    fake.act(cx, |ws, _, _| {
        let text = &question_item(ws).text;
        assert!(text.starts_with("Completed by the agent"), "{text}");
    });
}

#[gpui_kit::test]
fn an_agent_answers_a_question_and_nothing_else(cx: &mut TestAppContext) {
    use serde_json::json;

    let fake = asked(cx);
    let chat = fake.thread.clone();
    fake.act(cx, |ws, _, cx| {
        let listed = ws
            .agent_questions(&chat, &json!({"action": "list"}), cx)
            .unwrap();
        let id = listed["requestIds"][0].as_str().unwrap().to_owned();
        let read = ws
            .agent_questions(&chat, &json!({"action": "read", "requestId": id}), cx)
            .unwrap();
        assert_eq!(read["questions"][0]["id"], "store");
        // Only a question of the list can be answered: no other request.
        let other = json!({"action": "respond", "requestId": "99-permission", "answers": {}});
        assert!(
            ws.agent_questions(&chat, &other, cx)
                .is_err_and(|e| e.contains("not found"))
        );
        let answer = json!({"action": "respond", "requestId": id,
            "answers": {"store": "Redis"}});
        ws.agent_questions(&chat, &answer, cx).unwrap();
    });
    fake.wait(cx, |ws| ws.cards.is_empty() && fake.idle(ws));
    let sent = fake.answers();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("\"store\":\"r\""), "{sent:?}");
}
