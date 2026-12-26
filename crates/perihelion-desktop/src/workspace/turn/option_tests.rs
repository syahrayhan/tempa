//! The chat's picks reach a new session in the order that decides what it
//! offers: backend, model, then the rest.

use super::prompt_tests::Fake;
use super::send_tests::commit;
use super::*;
use crate::workspace::multi_model::ModelPick;
use perihelion_engine::WorkspaceChoice;
use std::time::Duration;

/// An agent whose model and speed options depend on the backend and the model,
/// with a plan mode. The first word of `$0.how` is the model its session starts
/// on; the rest say how it misbehaves: `refuse` plan mode, `deny` a backend,
/// list `nobackend`, refuse a model or `fast` (`nomodel`, `nofast`), take the model by `session/set_model` only (`plain`), or
/// leave a pick unanswered (`mute`), or bring a session back without listing
/// options (`bare`). `$0.hold` holds the answer to a pick back and `$0.wait`
/// the new session.
const AGENT: &str = r#"backend=a; model=; fast=off
ch() { printf '{"value":"%s","name":"%s"}' "$1" "$1"; }
opt() { printf '{"id":"%s","name":"%s","type":"select","currentValue":"%s","options":[%s]}' "$1" "$1" "$2" "$3"; }
config() {
  models="$(ch m1),$(ch m2)"; [ $backend = b ] && models="$(ch b1),$(ch b2)"
  list=$(opt effort high "$(ch high)")
  case $how in *nobackend*) ;; *) list="$list,$(opt provider $backend "$(ch a),$(ch b)")" ;; esac
  case $how in *plain*) ;; *) list="$list,$(opt model $model "$models")" ;; esac
  case $model in m2|b1|b2) list="$list,$(opt fast $fast "$(ch off),$(ch on)")" ;; esac
  case $how in *modeopt*) list="$list,{\"id\":\"mode\",\"name\":\"Mode\",\"category\":\"mode\",\"type\":\"select\",\"currentValue\":\"ask\",\"options\":[$(ch ask),$(ch bypass)]}" ;; esac
  printf '[%s]' "$list"
}
modes='{"currentModeId":"default","availableModes":[{"id":"default","name":"Default"},{"id":"plan","name":"Plan"}]}'
while IFS= read -r line; do
printf '%s\n' "$line" >> "$0"
how=$(cat "$0.how")
[ -z "$model" ] && model=${how%% *}
id=${line#*\"id\":}; id=${id%%[!0-9]*}
reply() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$1"; }
error() { reply '"error":{"code":-32603,"message":"not now"}'; }
case "$line" in
*'"method":"initialize"'*) reply '"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}' ;;
*'"method":"session/load"'*) case $how in
    *bare*) reply "\"result\":{\"modes\":$modes}" ;;
    *) reply "\"result\":{\"modes\":$modes,\"configOptions\":$(config)}" ;;
  esac ;;
*'"method":"session/new"'*) while [ -f "$0.wait" ]; do sleep 0.02; done
  reply "\"result\":{\"sessionId\":\"s1\",\"modes\":$modes,\"configOptions\":$(config)}" ;;
*'"method":"session/set_mode"'*) case $how in *refuse*) error ;; *) reply '"result":{}' ;; esac ;;
*'"method":"session/set_config_option"'*|*'"method":"session/set_model"'*)
  while [ -f "$0.hold" ]; do sleep 0.02; done
  value=${line#*\"value\":\"}; value=${value%%\"*}
  case "$line" in
    *'"modelId":"'*) model=${line#*\"modelId\":\"}; model=${model%%\"*} ;;
    *'"configId":"provider"'*) case "$how $value" in *deny*b) ;; *) backend=$value; [ $value = b ] && model=b1 ;; esac ;;
    *'"configId":"model"'*) case $how in *nomodel*) ;; *) model=$value ;; esac ;;
    *'"configId":"fast"'*) case $how in *nofast*) ;; *) fast=$value ;; esac ;;
  esac
  case "$how $line" in
    *mute*) ;;
    *deny*'"configId":"provider"'*'"value":"b"'*|*nomodel*'"configId":"model"'*) error ;;
    *nofast*'"configId":"fast"'*) error ;;
    *) reply "\"result\":{\"configOptions\":$(config)}" ;;
  esac ;;
*'"method":"session/prompt"'*) reply '"result":{"stopReason":"end_turn"}' ;;
esac
done"#;

fn launch(
    fake: &Fake,
    cx: &mut gpui_kit::TestAppContext,
    mode: InteractionMode,
    model: &str,
    options: &[(&str, &str)],
    text: &str,
) {
    let target = TurnTarget {
        thread_id: fake.thread.clone(),
        workdir: fake.folder.path().into(),
        model: Some(model.into()),
        options: options
            .iter()
            .map(|(id, value)| (id.to_string(), value.to_string()))
            .collect(),
    };
    let choice = fake.choice.clone();
    let message = TurnMessage::Composer(ComposerDraft {
        text: text.to_owned(),
        ..ComposerDraft::default()
    });
    fake.act(cx, |ws, w, cx| {
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == choice.provider)
            .unwrap();
        ws.interaction_mode = mode;
        assert!(ws.launch_turn(target, choice, message, Vec::new(), w, cx));
    });
}

/// What was set, in order.
fn picked(fake: &Fake) -> Vec<String> {
    let log = [
        fake.requests("session/set_config_option"),
        fake.requests("session/set_model"),
    ];
    let mut lines: Vec<serde_json::Value> = log
        .concat()
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    lines.sort_by_key(|line| line["id"].as_u64());
    lines
        .iter()
        .map(|line| {
            let text = |name: &str| line["params"][name].as_str();
            match text("modelId") {
                Some(model) => format!("set_model={model}"),
                None => format!("{}={}", text("configId").unwrap(), text("value").unwrap()),
            }
        })
        .collect()
}

/// The message never went and is back in the composer, the notice says why
/// and the session is gone. `before` prompts had gone already.
fn assert_withheld(
    fake: &Fake,
    cx: &mut gpui_kit::TestAppContext,
    before: usize,
    text: &str,
    why: &str,
) {
    assert_eq!(fake.prompts().len(), before);
    fake.act(cx, |ws, _, cx| {
        assert!(!ws.live.contains_key(&fake.key));
        assert_eq!(ws.composer.read(cx).value().as_ref(), text);
        let notice = ws.notice.clone().unwrap_or_default();
        assert!(notice.contains(why), "{notice}");
    });
}

/// Sends one message of a chat with these picks and returns what was set, in
/// order, before the prompt.
fn sent(
    cx: &mut gpui_kit::TestAppContext,
    starts_on: &str,
    model: &str,
    options: &[(&str, &str)],
) -> (Fake, Vec<String>) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how(starts_on);
    launch(&fake, cx, InteractionMode::Default, model, options, "go");
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    let set = picked(&fake);
    (fake, set)
}

#[gpui_kit::test]
fn a_pick_the_chosen_model_offers_is_sent_after_the_model(cx: &mut gpui_kit::TestAppContext) {
    let (_fake, set) = sent(cx, "m1", "m2", &[("fast", "on")]);
    assert_eq!(set, ["model=m2", "fast=on"]);
}

#[gpui_kit::test]
fn a_pick_the_chosen_model_lacks_is_not_sent(cx: &mut gpui_kit::TestAppContext) {
    let (_fake, set) = sent(cx, "m2", "m1", &[("fast", "on")]);
    assert_eq!(set, ["model=m1"]);
}

/// A mode saved as an option, by any route, must not override the chat's runtime mode.
#[gpui_kit::test]
fn a_saved_mode_option_is_never_sent(cx: &mut gpui_kit::TestAppContext) {
    let (_fake, set) = sent(
        cx,
        "m1 modeopt",
        "m2",
        &[("mode", "bypass"), ("fast", "on")],
    );
    assert_eq!(set, ["model=m2", "fast=on"]);
}

#[gpui_kit::test]
fn the_backend_goes_first_and_decides_the_rest(cx: &mut gpui_kit::TestAppContext) {
    let (fake, set) = sent(cx, "m1", "b1", &[("fast", "on"), ("provider", "b")]);
    assert_eq!(set, ["provider=b", "fast=on"]);
    // A pick the agent doesn't offer shows as the agent's own value.
    fake.act(cx, |ws, _, _| {
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        ws.selected_options.insert("fast".into(), "turbo".into());
        let shown = ws.option_specs().into_iter().find(|s| s.id == "fast");
        assert_eq!(shown.unwrap().current, "on");
    });
}

#[gpui_kit::test]
fn a_plan_mode_refused_while_the_picks_are_out_gives_the_command_back(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1 refuse");
    launch(&fake, cx, InteractionMode::Plan, "m2", &[], "/deploy now");
    fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
    assert_eq!(fake.prompts().len(), 0);
    fake.act(cx, |ws, _, cx| {
        assert_eq!(ws.composer.read(cx).value().as_ref(), "/deploy now");
        let notice = ws.notice.clone().unwrap();
        assert!(notice.contains("plan mode"), "{notice}");
    });
}

#[gpui_kit::test]
fn a_backend_that_is_gone_or_refused_withholds_the_message(cx: &mut gpui_kit::TestAppContext) {
    for (how, backend, why) in [
        ("m1", "z", "\u{201c}z\u{201d} is no longer offered"),
        ("m1 deny", "b", "did not switch to the backend"),
    ] {
        let fake = Fake::with_agent(cx, AGENT);
        fake.how(how);
        launch(
            &fake,
            cx,
            InteractionMode::Default,
            "m2",
            &[("provider", backend)],
            "go",
        );
        fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
        assert_withheld(&fake, cx, 0, "go", why);
    }
}

#[gpui_kit::test]
fn a_backend_pick_an_agent_without_backends_cannot_take_is_dropped_once_said(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1 nobackend");
    fake.act(cx, |ws, _, _| {
        ws.selected_options.insert("provider".into(), "z".into());
    });
    launch(
        &fake,
        cx,
        InteractionMode::Default,
        "m1",
        &[("provider", "z")],
        "go",
    );
    fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
    assert_withheld(&fake, cx, 0, "go", "lists no backends now");
    fake.act(cx, |ws, _, _| {
        assert!(!ws.selected_options.contains_key("provider"));
    });
}

#[gpui_kit::test]
fn picks_made_while_an_answer_is_out_are_the_ones_sent(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    let hold = fake.hold();
    let options = [("provider", "b"), ("fast", "off")];
    launch(&fake, cx, InteractionMode::Default, "b1", &options, "go");
    fake.wait(cx, |_| picked(&fake).len() == 1);
    fake.act(cx, |ws, _, cx| {
        ws.select_model("b2".into(), cx);
        ws.select_option("fast".into(), "on".into(), cx);
    });
    std::fs::remove_file(hold).unwrap();
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    assert_eq!(picked(&fake), ["provider=b", "model=b2", "fast=on"]);
}

#[gpui_kit::test]
fn a_model_without_a_config_option_is_waited_for(cx: &mut gpui_kit::TestAppContext) {
    let (_fake, set) = sent(cx, "m1 plain", "m2", &[("fast", "on")]);
    assert_eq!(set, ["set_model=m2", "fast=on"]);
}

#[gpui_kit::test]
fn a_pick_that_is_never_answered_ends_the_turn(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1 mute");
    launch(&fake, cx, InteractionMode::Default, "m2", &[], "go");
    fake.wait(cx, |_| picked(&fake).len() == 1);
    // An answer for another session is not this one's.
    fake.act(cx, |ws, _, cx| {
        let answer = AgentEvent::ConfigOptionAnswered {
            session_id: "other".into(),
            config_id: "model".into(),
            value: "m2".into(),
            ok: true,
        };
        let generation = ws.live[&fake.key].generation;
        ws.on_agent_event(&fake.key, generation, answer, cx);
        // Nor is the answer to another value of the same option.
        let answer = AgentEvent::ConfigOptionAnswered {
            session_id: "s1".into(),
            config_id: "model".into(),
            value: "m1".into(),
            ok: true,
        };
        ws.on_agent_event(&fake.key, generation, answer, cx);
    });
    assert_eq!(fake.prompts().len(), 0);
    cx.executor().advance_clock(Duration::from_secs(31));
    fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
    assert_withheld(&fake, cx, 0, "go", "did not answer");
}

#[gpui_kit::test]
fn stop_while_a_pick_is_out_lets_the_next_message_go(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1 mute");
    launch(&fake, cx, InteractionMode::Default, "m2", &[], "go");
    fake.wait(cx, |_| picked(&fake).len() == 1);
    fake.act(cx, |ws, _, cx| ws.stop_turn(cx));
    fake.wait(cx, |ws| fake.idle(ws));
    assert_eq!(fake.prompts().len(), 0);
    fake.how("m1");
    launch(&fake, cx, InteractionMode::Default, "m2", &[], "again");
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
}

/// The agent stops, so that the next message brings its session back.
fn end_agent(fake: &Fake, cx: &mut gpui_kit::TestAppContext) {
    fake.act(cx, |ws, _, _| {
        ws.live.remove(&fake.key).unwrap().connection.shutdown();
    });
}

#[gpui_kit::test]
fn a_pick_made_while_the_session_opens_is_the_one_sent(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    let wait = fake.file("wait");
    launch(
        &fake,
        cx,
        InteractionMode::Default,
        "m1",
        &[("provider", "a")],
        "go",
    );
    fake.wait(cx, |_| fake.requests("session/new").len() == 1);
    fake.act(cx, |ws, _, cx| {
        ws.select_option("provider".into(), "b".into(), cx);
        ws.select_model("b2".into(), cx);
    });
    std::fs::remove_file(wait).unwrap();
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    assert_eq!(picked(&fake), ["provider=b", "model=b2"]);
}

#[gpui_kit::test]
fn a_pick_made_while_the_turn_is_planned_is_the_one_sent(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    fake.act(cx, |ws, w, cx| {
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        let target = TurnTarget {
            thread_id: fake.thread.clone(),
            workdir: fake.folder.path().into(),
            model: Some("m1".into()),
            options: vec![("provider".into(), "a".into())],
        };
        let message = TurnMessage::from("go".to_owned());
        assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
        ws.select_option("provider".into(), "b".into(), cx);
        ws.select_model("b2".into(), cx);
    });
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    assert_eq!(picked(&fake), ["provider=b", "model=b2"]);
}

#[gpui_kit::test]
fn a_restored_session_whose_backend_is_gone_gives_the_message_back(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (fake, _) = sent(cx, "m1", "m1", &[("provider", "a")]);
    end_agent(&fake, cx);
    launch(
        &fake,
        cx,
        InteractionMode::Default,
        "m1",
        &[("provider", "z")],
        "second",
    );
    fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
    assert_eq!(fake.requests("session/load").len(), 1);
    assert_eq!(fake.prompts().len(), 1);
    fake.act(cx, |ws, _, cx| {
        assert!(!ws.live.contains_key(&fake.key));
        assert_eq!(ws.composer.read(cx).value().as_ref(), "second");
    });
}

#[gpui_kit::test]
fn a_restored_session_that_lists_nothing_is_judged_by_what_it_last_listed(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (fake, _) = sent(cx, "m1", "b1", &[("provider", "b")]);
    end_agent(&fake, cx);
    fake.how("m1 bare");
    let picks = [("provider", "b")];
    launch(&fake, cx, InteractionMode::Default, "b1", &picks, "second");
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    assert_eq!(picked(&fake), ["provider=b", "provider=b"]);
    end_agent(&fake, cx);
    let picks = [("provider", "z")];
    launch(&fake, cx, InteractionMode::Default, "b1", &picks, "third");
    fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
    assert_eq!(fake.prompts().len(), 2);
    fake.act(cx, |ws, _, _| {
        let notice = ws.notice.clone().unwrap();
        assert!(notice.contains("Pick another"), "{notice}");
    });
}

/// A chat that already ran picks what its agent refuses, and sends the next
/// message with it: after the refusal was said, and `at_once` as well.
fn refused_between_turns(
    cx: &mut gpui_kit::TestAppContext,
    how: &str,
    started: (&str, &str, &str),
    picked: (&str, &str, &str),
    why: &str,
    at_once: &[bool],
) {
    for &at_once in at_once {
        let fake = Fake::with_agent(cx, AGENT);
        fake.how(how);
        let (model, id, value) = started;
        launch(
            &fake,
            cx,
            InteractionMode::Default,
            model,
            &[(id, value)],
            "go",
        );
        fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
        let (model, id, value) = picked;
        let pick = |ws: &mut Workspace, cx: &mut Context<Workspace>| {
            if model == started.0 {
                ws.select_option(id.into(), value.into(), cx);
            } else {
                ws.select_model(model.into(), cx);
            }
        };
        let send = |cx: &mut gpui_kit::TestAppContext, text| {
            launch(
                &fake,
                cx,
                InteractionMode::Default,
                model,
                &[(id, value)],
                text,
            );
        };
        if at_once {
            fake.act(cx, |ws, w, cx| {
                pick(ws, cx);
                let target = TurnTarget {
                    thread_id: fake.thread.clone(),
                    workdir: fake.folder.path().into(),
                    model: Some(model.into()),
                    options: vec![(id.into(), value.into())],
                };
                let message = TurnMessage::Composer(ComposerDraft {
                    text: "second".to_owned(),
                    ..ComposerDraft::default()
                });
                assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
            });
        } else {
            fake.act(cx, |ws, _, cx| pick(ws, cx));
            fake.wait(cx, |ws| ws.notice.is_some());
            send(cx, "second");
        }
        fake.wait(cx, |ws| fake.idle(ws) && !ws.live.contains_key(&fake.key));
        assert_withheld(&fake, cx, 1, "second", why);
        // The session is brought back and asked again: still no.
        send(cx, "third");
        fake.wait(cx, |ws| fake.idle(ws) && !ws.live.contains_key(&fake.key));
        assert_eq!(fake.prompts().len(), 1);
        // With what it had before, the message goes.
        let (model, id, value) = started;
        launch(
            &fake,
            cx,
            InteractionMode::Default,
            model,
            &[(id, value)],
            "fourth",
        );
        fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    }
}

#[gpui_kit::test]
fn a_backend_refused_between_turns_takes_no_message_to_the_old_one(
    cx: &mut gpui_kit::TestAppContext,
) {
    refused_between_turns(
        cx,
        "m1 deny",
        ("m1", "provider", "a"),
        ("m1", "provider", "b"),
        "did not switch to the backend",
        &[false, true],
    );
}

#[gpui_kit::test]
fn a_model_refused_between_turns_takes_no_message_to_the_old_one(
    cx: &mut gpui_kit::TestAppContext,
) {
    refused_between_turns(
        cx,
        "m1 nomodel",
        ("m1", "effort", "high"),
        ("m2", "effort", "high"),
        "did not switch to \u{201c}m2\u{201d}",
        // Another model is another session: nothing to ask the old one.
        &[false],
    );
}

#[gpui_kit::test]
fn an_option_refused_between_turns_takes_no_message_to_the_old_one(
    cx: &mut gpui_kit::TestAppContext,
) {
    refused_between_turns(
        cx,
        "m2 nofast",
        ("m2", "fast", "off"),
        ("m2", "fast", "on"),
        "did not switch to \u{201c}on\u{201d}",
        &[false, true],
    );
}

#[gpui_kit::test]
fn a_pick_taken_back_while_it_is_refused_lets_the_message_go(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m2 nofast");
    let off = [("fast", "off")];
    launch(&fake, cx, InteractionMode::Default, "m2", &off, "go");
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    fake.act(cx, |ws, _, cx| {
        ws.select_option("fast".into(), "on".into(), cx)
    });
    fake.wait(cx, |ws| ws.notice.is_some());
    fake.act(cx, |ws, w, cx| {
        let target = TurnTarget {
            thread_id: fake.thread.clone(),
            workdir: fake.folder.path().into(),
            model: Some("m2".into()),
            options: vec![("fast".into(), "on".into())],
        };
        let message = TurnMessage::from("second".to_owned());
        assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
        assert_eq!(fake.prompts().len(), 1, "the answer is waited for");
        ws.select_option("fast".into(), "off".into(), cx);
    });
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
}

#[gpui_kit::test]
fn a_model_picked_while_the_worktree_is_made_is_the_one_sent(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    commit(fake.folder.path());
    let mut thread = None;
    fake.act(cx, |ws, w, cx| {
        let project = ws.projects[0].project.id.clone();
        let made = ws
            .engine
            .create_unstarted_thread(&project, "New chat", Isolation::Worktree, false, None)
            .unwrap();
        let choice = WorkspaceChoice::NewWorktree {
            base: None,
            from_origin: false,
        };
        ws.engine
            .set_workspace_choice(&made.id, choice, &[])
            .unwrap();
        ws.reload_projects();
        ws.open_thread(&made.id, w, cx);
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        let target = TurnTarget {
            thread_id: made.id.clone(),
            workdir: fake.folder.path().into(),
            model: Some("m1".into()),
            options: Vec::new(),
        };
        let message = TurnMessage::from("go".to_owned());
        assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
        assert!(ws.strip.making.contains_key(&made.id));
        ws.select_model("m2".into(), cx);
        thread = Some(made.id);
    });
    let thread = thread.unwrap();
    fake.wait(cx, |ws| {
        fake.prompts().len() == 1
            && ws.preparing.is_empty()
            && !ws.strip.making.contains_key(&thread)
    });
    assert_eq!(picked(&fake), ["model=m2"]);
}

#[gpui_kit::test]
fn a_model_picked_while_several_chats_are_made_is_the_one_sent(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    commit(fake.folder.path());
    fake.act(cx, |ws, _, _| {
        ws.reload_agents();
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        ws.open.as_mut().unwrap().repository = Some(true);
        let picks = ["m1", "default"].map(|model| ModelPick {
            scope: fake.choice.provider_scope(),
            model: model.into(),
            label: model.into(),
        });
        ws.multi_models.insert(fake.thread.clone(), picks.into());
    });
    // Not `act`, which would let every chat be made at once.
    cx.update_window(fake.frame, |_, w, app| {
        fake.workspace.update(app, |ws, cx| {
            let draft = ComposerDraft {
                text: "go".to_owned(),
                ..ComposerDraft::default()
            };
            ws.send_to_models(draft, w, cx);
        });
    })
    .unwrap();
    // The first chat is there, the second not yet.
    let made = |ws: &Workspace| ws.preparing.iter().find(|id| **id != fake.thread).cloned();
    let first = loop {
        if let Some(id) = fake.workspace.read_with(cx, |ws, _| made(ws)) {
            break id;
        }
        assert!(cx.executor().tick(), "no chat was made");
    };
    fake.act(cx, |ws, w, cx| {
        ws.reload_projects();
        ws.open_thread(&first, w, cx);
        assert_eq!(ws.selected_model.as_deref(), Some("m1"));
        ws.select_model("m2".into(), cx);
    });
    fake.wait(cx, |ws| {
        fake.prompts().len() == 2 && ws.preparing.is_empty()
    });
    assert_eq!(picked(&fake), ["model=m2"]);
}

#[gpui_kit::test]
fn a_pick_still_on_its_way_is_waited_for_and_then_the_message_goes(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (fake, _) = sent(cx, "m2", "m2", &[("fast", "off")]);
    let hold = fake.hold();
    cx.update_window(fake.frame, |_, w, app| {
        fake.workspace.update(app, |ws, cx| {
            ws.select_option("fast".into(), "on".into(), cx);
            let target = TurnTarget {
                thread_id: fake.thread.clone(),
                workdir: fake.folder.path().into(),
                model: Some("m2".into()),
                options: vec![("fast".into(), "on".into())],
            };
            let message = TurnMessage::from("second".to_owned());
            assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
        });
    })
    .unwrap();
    fake.wait(cx, |ws| {
        !ws.preparing.contains(&fake.thread) && ws.live[&fake.key].pending_prompt.is_some()
    });
    assert_eq!(fake.prompts().len(), 1);
    std::fs::remove_file(hold).unwrap();
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    assert_eq!(fake.requests("session/new").len(), 1);
}

#[gpui_kit::test]
fn a_model_the_session_never_took_takes_no_second_message(cx: &mut gpui_kit::TestAppContext) {
    // The first goes as before, with the agent's refusal said.
    let (fake, _) = sent(cx, "m1 nomodel", "m2", &[]);
    launch(&fake, cx, InteractionMode::Default, "m2", &[], "second");
    fake.wait(cx, |ws| fake.idle(ws) && !ws.live.contains_key(&fake.key));
    assert_withheld(
        &fake,
        cx,
        1,
        "second",
        "did not switch to \u{201c}m2\u{201d}",
    );
}

/// A project action the first message of a new worktree waits for.
fn waits_for(ws: &mut Workspace) {
    ws.settings = ws
        .engine
        .update_settings(|s| {
            s.recover_composer_drafts = true;
            s.project_actions = vec![perihelion_engine::ProjectAction {
                id: "up".into(),
                name: "Up".into(),
                command: "sleep 60".into(),
                run_on_worktree_create: true,
                run_async: false,
                ..Default::default()
            }];
        })
        .unwrap();
}

/// Lets the shells and the timers of a waiting message run until `done`.
fn advance(fake: &Fake, cx: &mut gpui_kit::TestAppContext, done: impl Fn(&Workspace) -> bool) {
    let started = std::time::Instant::now();
    loop {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        if fake.workspace.read_with(cx, |ws, _| done(ws)) {
            return;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_new_worktrees_action_leaves_the_checkout_and_the_keys_and_stop_ends_the_wait(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    commit(fake.folder.path());
    let mut thread = None;
    fake.act(cx, |ws, w, cx| {
        waits_for(ws);
        let project = ws.projects[0].project.id.clone();
        let made = ws
            .engine
            .create_unstarted_thread(&project, "New chat", Isolation::Worktree, false, None)
            .unwrap();
        let choice = WorkspaceChoice::NewWorktree {
            base: None,
            from_origin: false,
        };
        ws.engine
            .set_workspace_choice(&made.id, choice, &[])
            .unwrap();
        ws.reload_projects();
        ws.open_thread(&made.id, w, cx);
        ws.composer.update(cx, |input, cx| input.focus(w, cx));
        let target = TurnTarget {
            thread_id: made.id.clone(),
            workdir: fake.folder.path().into(),
            model: Some("m1".into()),
            options: Vec::new(),
        };
        let message = TurnMessage::from("go".to_owned());
        assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
        thread = Some(made.id);
    });
    let thread = thread.unwrap();
    advance(&fake, cx, |ws| {
        ws.actions.waiting.contains_key(&thread) && !ws.terminals.is_empty()
    });
    fake.act(cx, |ws, w, cx| {
        // Only the new worktree is busy, and the message box keeps the keys.
        assert!(ws.git_busy.read(cx).is_empty());
        assert!(ws.composer.focus_handle(cx).is_focused(w));
        assert!(ws.making_open() && ws.unsent_warning("quit").is_some());
        ws.stop(cx);
    });
    advance(&fake, cx, |ws| {
        ws.actions.waiting.is_empty() && ws.preparing.is_empty()
    });
    assert!(fake.prompts().is_empty());
}

#[cfg(unix)]
#[gpui_kit::test]
fn a_message_to_several_models_is_kept_until_their_worktree_actions_end(
    cx: &mut gpui_kit::TestAppContext,
) {
    let fake = Fake::with_agent(cx, AGENT);
    fake.how("m1");
    commit(fake.folder.path());
    let source = fake.thread.clone();
    fake.act(cx, |ws, w, cx| {
        waits_for(ws);
        ws.reload_agents();
        ws.agent_ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        ws.open.as_mut().unwrap().repository = Some(true);
        let picks = ["m1", "default"].map(|model| ModelPick {
            scope: fake.choice.provider_scope(),
            model: model.into(),
            label: model.into(),
        });
        ws.multi_models.insert(fake.thread.clone(), picks.into());
        ws.composer
            .update(cx, |input, cx| input.set_value("go", w, cx));
        let draft = ws.current_draft(cx);
        ws.send_to_models(draft, w, cx);
    });
    let kept = |ws: &Workspace| ws.engine.store().saved_composer_draft(&source).unwrap();
    advance(&fake, cx, |ws| {
        ws.actions.waiting.len() == 2 && !ws.preparing.contains(&source)
    });
    fake.act(cx, |ws, _, _| {
        assert_eq!(kept(ws).map(|draft| draft.text).as_deref(), Some("go"));
        assert!(
            ws.unsent_warning("quit")
                .unwrap()
                .contains("project action")
        );
    });
    // Closing their terminals lets them go.
    fake.act(cx, |ws, w, cx| {
        let tabs: Vec<_> = (ws.terminals.values().flatten())
            .map(|tab| tab.entity_id())
            .collect();
        for tab in tabs {
            ws.close_action_tab(tab, w, cx);
        }
    });
    advance(&fake, cx, |ws| {
        ws.actions.waiting.is_empty() && fake.prompts().len() == 2
    });
    fake.act(cx, |ws, _, _| {
        assert!(kept(ws).is_none());
        assert!(ws.unsent_warning("quit").is_none());
    });
}
