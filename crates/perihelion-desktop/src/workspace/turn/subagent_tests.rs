//! An agent's own subagents in the window, with a fake agent.

use super::prompt_tests::Fake;
use super::*;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;

/// Runs two subagents that each ask before they go on.
const TWO_SUBAGENTS: &str = r#"answered=0
while IFS= read -r line; do
printf '%s\n' "$line" >> "$0"
id=${line#*\"id\":}; id=${id%%[!0-9]*}
reply() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$1" "$2"; }
upd() { printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":%s}}\n' "$1" "$2"; }
ask() { printf '{"jsonrpc":"2.0","id":%s,"method":"session/request_permission","params":{"sessionId":"%s","toolCall":{"toolCallId":"t1","title":"%s","kind":"execute"},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"reject","name":"Reject","kind":"reject_once"}]}}\n' "$1" "$2" "$3"; }
case "$line" in
*'"id":101,'*|*'"id":102,'*) answered=$((answered+1))
  [ $answered = 2 ] && reply "$prompt" '"result":{"stopReason":"end_turn"}' ;;
*'"method":"initialize"'*) reply "$id" '"result":{"protocolVersion":1,"agentCapabilities":{}}' ;;
*'"method":"session/new"'*) reply "$id" '"result":{"sessionId":"s1"}' ;;
*'"method":"session/prompt"'*) prompt=$id
  for c in a b; do upd s1 "{\"sessionUpdate\":\"subagent_update\",\"sessionId\":\"$c\",\"title\":\"Agent $c\",\"state\":{\"state\":\"running\"}}"; done
  upd a '{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Looking."}}'
  ask 101 a "run a"
  ask 102 b "run b" ;;
esac
done"#;

#[gpui_kit::test]
fn subagents_ask_in_their_parents_chat_and_open_read_only(cx: &mut TestAppContext) {
    let fake = Fake::with_agent(cx, TWO_SUBAGENTS);
    fake.act(cx, |ws, window, cx| {
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|agent| agent.provider == fake.choice.provider)
            .unwrap();
        ws.composer.update(cx, |state, cx| {
            state.set_value("split the work".to_string(), window, cx)
        });
        ws.send(window, cx);
    });
    let card = |ws: &Workspace| {
        let open = ws.open.as_ref()?;
        Some(open.permission.as_ref()?.title.to_string())
    };
    fake.wait(cx, |ws| {
        card(ws).as_deref() == Some("Agent a (subagent): run a")
    });
    assert!(fake.requests("initialize")[0].contains("\"subagents\""));
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.native_subagents.get(&fake.thread), Some(&2));
    });

    fake.act(cx, |ws, _, cx| {
        ws.answer_permission(Some("allow".into()), cx)
    });
    // The other one waited behind it, and only the first was answered.
    fake.wait(cx, |ws| {
        card(ws).as_deref() == Some("Agent b (subagent): run b")
    });
    fake.act(cx, |ws, _, cx| {
        ws.answer_permission(Some("reject".into()), cx)
    });
    fake.wait(cx, |ws| fake.idle(ws));
    let answered = |id: &str| {
        let answers = fake.requests_with(&format!("\"id\":{id},"));
        assert_eq!(answers.len(), 1, "{answers:?}");
        answers.into_iter().next().unwrap()
    };
    assert!(answered("101").contains("\"allow\""));
    assert!(answered("102").contains("\"reject\""));

    let engine = fake.workspace.read_with(cx, |ws, _| ws.engine.clone());
    let children = engine.subagents_of(&fake.thread).unwrap();
    assert_eq!(children.len(), 2);
    let child = children[0].thread_id.clone();
    fake.act(cx, |ws, window, cx| ws.open_thread(&child, window, cx));
    fake.workspace.read_with(cx, |ws, _| {
        let open = ws.open.as_ref().unwrap();
        assert!(ws.viewing_subagent(open));
        assert!(open.items.iter().any(|item| item.text == "Looking."));
    });
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        assert!(window.find("subagent-read-only").visible());
        window.click("subagent-parent", app);
    })
    .unwrap();
    cx.run_until_parked();
    fake.workspace.read_with(cx, |ws, _| {
        let open = ws.open.as_ref().unwrap();
        assert_eq!(open.thread.id, fake.thread);
        assert!(!ws.viewing_subagent(open));
    });
}
