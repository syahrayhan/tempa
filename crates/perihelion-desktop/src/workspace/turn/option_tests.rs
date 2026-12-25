//! The chat's picks reach a new session in the order that decides what it
//! offers: backend, model, then the rest.

use super::prompt_tests::Fake;
use super::*;
use std::time::Duration;

/// An agent whose model and speed options depend on the backend and the model,
/// with a plan mode. The first word of `$0.how` is the model its session starts
/// on; the rest say how it misbehaves: `refuse` plan mode, `deny` a backend,
/// list `nobackend`, take the model by `session/set_model` only (`plain`), or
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
    *'"configId":"provider"'*) case $how in *deny*) ;; *) backend=$value; [ $value = b ] && model=b1 ;; esac ;;
    *'"configId":"model"'*) model=$value ;;
    *'"configId":"fast"'*) fast=$value ;;
  esac
  case "$how $line" in
    *mute*) ;;
    *deny*'"configId":"provider"'*) error ;;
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
/// and the session is gone.
fn assert_withheld(fake: &Fake, cx: &mut gpui_kit::TestAppContext, text: &str, why: &str) {
    assert_eq!(fake.prompts().len(), 0);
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
        assert_withheld(&fake, cx, "go", why);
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
    assert_withheld(&fake, cx, "go", "lists no backends now");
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
            ok: true,
        };
        let generation = ws.live[&fake.key].generation;
        ws.on_agent_event(&fake.key, generation, answer, cx);
    });
    assert_eq!(fake.prompts().len(), 0);
    cx.executor().advance_clock(Duration::from_secs(31));
    fake.wait(cx, |ws| fake.idle(ws) && ws.notice.is_some());
    assert_withheld(&fake, cx, "go", "did not answer");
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
