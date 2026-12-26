//! An agent's own subagents in the window, with a fake agent.

use super::prompt_tests::Fake;
use super::*;
use crate::workspace::right_panel::Surface;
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
  for c in a b c d e f g h; do upd s1 "{\"sessionUpdate\":\"subagent_update\",\"sessionId\":\"$c\",\"title\":\"Agent $c\",\"state\":{\"state\":\"running\"}}"; done
  upd a '{"sessionUpdate":"session_message","messageId":"m","senderSessionId":"s1","recipientSessionId":"a","content":[{"type":"text","text":"Look around."}]}'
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
        assert_eq!(ws.native_subagents.get(&fake.thread), Some(&8));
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
    assert_eq!(children.len(), 8);
    let named = |title: &str| {
        let chats = children.iter().map(|child| child.thread_id.clone());
        let mut named = chats.filter(|id| {
            let chat = engine.store().get_thread(id).unwrap().unwrap();
            chat.title == title
        });
        named.next().unwrap()
    };
    let child = named("Agent a");
    fake.act(cx, |ws, window, cx| ws.open_thread(&child, window, cx));
    fake.workspace.read_with(cx, |ws, _| {
        let open = ws.open.as_ref().unwrap();
        assert!(ws.viewing_subagent(open));
        assert!(open.items.iter().any(|item| item.text == "Looking."));
    });
    // Nothing on its messages writes into it, and nothing sends.
    let button = |id: &ThreadId, name: &str, text: &str| {
        let items = engine.thread_view(id).unwrap().items;
        let item = items.iter().find(|item| item.text == text).unwrap();
        SharedString::from(format!("{name}-{}", item.id))
    };
    let buttons = [
        button(&child, "edit-from-here", "Look around."),
        button(&child, "reply-action", "Looking."),
    ];
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        for id in &buttons {
            assert!(window.try_find(id.clone()).is_none(), "{id}");
        }
    })
    .unwrap();
    fake.act(cx, |ws, window, cx| {
        ws.composer
            .update(cx, |state, cx| state.set_value("go on", window, cx));
        assert!(!ws.send(window, cx));
        assert!(ws.notice.as_ref().unwrap().contains("read-only"));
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
    // Only a chat made from the parent can give its work back.
    for (of, gives_back) in [(&child, false), (&fake.thread, true)] {
        let fork = engine.fork_thread(of, None, "Fork").unwrap().id;
        fake.act(cx, |ws, window, cx| ws.open_thread(&fork, window, cx));
        cx.update_window(fake.frame, |_, window, app| {
            window.render_frame(app);
            assert_eq!(window.try_find("merge-back").is_some(), gives_back);
        })
        .unwrap();
        fake.act(cx, |ws, window, cx| {
            ws.open_thread(&fake.thread, window, cx)
        });
    }
    // The parent's own message keeps the button.
    let own = engine.thread_view(&fake.thread).unwrap().items;
    let own = own
        .into_iter()
        .find(|item| item.kind == ItemKind::UserMessage)
        .unwrap();
    let edit = SharedString::from(format!("edit-from-here-{}", own.id));
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        assert!(window.try_find(edit).is_some());
    })
    .unwrap();

    // The tab lists them, six first, and a row opens in a tab of the panel.
    fake.act(cx, |ws, window, cx| {
        ws.open_surface(Surface::Subagents, window, cx)
    });
    let listed = |id: &ThreadId| SharedString::from(format!("subagent-listed-{id}"));
    let shown = |cx: &mut TestAppContext| {
        cx.update_window(fake.frame, |_, window, app| {
            window.render_frame(app);
            children
                .iter()
                .filter(|child| window.try_find(listed(&child.thread_id)).is_some())
                .count()
        })
        .unwrap()
    };
    assert_eq!(shown(cx), 6);
    cx.update_window(fake.frame, |_, window, app| {
        window.click("subagents-more", app)
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(shown(cx), 8);
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        window.click(listed(&child), app);
    })
    .unwrap();
    cx.run_until_parked();
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.open.as_ref().unwrap().thread.id, fake.thread);
        assert_eq!(ws.surface(), Some(Surface::Thread(1)));
        assert!(
            ws.tab_panes[&child]
                .items
                .iter()
                .any(|item| item.text == "Looking.")
        );
    });
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        assert!(window.find("thread-tab").visible());
        window.click("thread-tab-main", app);
    })
    .unwrap();
    cx.run_until_parked();
    let open = |cx: &mut TestAppContext| fake.open_thread_id(cx);
    assert_eq!(open(cx), child);

    // The chat of a closed tab is not kept, and so not read at each turn end.
    fake.act(cx, |ws, window, cx| {
        ws.open_thread(&fake.thread, window, cx);
        ws.reload_thread_tabs();
        assert!(ws.tab_panes.contains_key(&child));
        ws.close_surface(Surface::Thread(1), window, cx);
        ws.reload_thread_tabs();
        assert!(ws.tab_panes.is_empty());
    });

    // With "Main view" chosen a click goes there, and the other way round.
    for (main, other, opens_main) in [
        (true, false, true),
        (true, true, false),
        (false, true, true),
        (false, false, false),
    ] {
        fake.act(cx, |ws, window, cx| {
            ws.open_thread(&fake.thread, window, cx);
            ws.settings.open_side_threads_in_main = main;
            ws.open_helper(&child, other, window, cx);
        });
        let expected = if opens_main { &child } else { &fake.thread };
        assert_eq!(&open(cx), expected, "setting {main}, other {other}");
    }

    // The thread details card names them under Lineage, newest first and six
    // at a time, and the chat above.
    let newest = named("Agent h");
    let row = |id: &ThreadId| SharedString::from(format!("lineage-row-{id}"));
    for (on, there, expected) in [
        (&fake.thread, &newest, true),
        (&fake.thread, &child, false),
        (&child, &fake.thread, true),
    ] {
        fake.act(cx, |ws, window, cx| {
            ws.open_thread(on, window, cx);
            ws.settings.show_details = true;
            ws.details_over_chat = true;
            cx.notify();
        });
        let found = cx
            .update_window(fake.frame, |_, window, app| {
                window.render_frame(app);
                window.try_find(row(there)).is_some()
            })
            .unwrap();
        assert_eq!(found, expected, "from {on} to {there}");
    }
}
