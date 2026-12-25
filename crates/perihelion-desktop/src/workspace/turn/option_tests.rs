//! The chat's picks reach a new session in the order that decides what it
//! offers: backend, model, then the rest.

use super::prompt_tests::Fake;
use super::*;

/// An agent whose model and speed options depend on the backend and the model.
/// `$0.how` is the model its session starts on.
const AGENT: &str = r#"backend=a; model=; fast=off
ch() { printf '{"value":"%s","name":"%s"}' "$1" "$1"; }
opt() { printf '{"id":"%s","name":"%s","type":"select","currentValue":"%s","options":[%s]}' "$1" "$1" "$2" "$3"; }
config() {
  models="$(ch m1),$(ch m2)"; [ $backend = b ] && models=$(ch b1)
  list="$(opt provider $backend "$(ch a),$(ch b)"),$(opt model $model "$models")"
  case $model in m2|b1) list="$list,$(opt fast $fast "$(ch off),$(ch on)")" ;; esac
  printf '[%s]' "$list"
}
while IFS= read -r line; do
printf '%s\n' "$line" >> "$0"
[ -z "$model" ] && model=$(cat "$0.how")
id=${line#*\"id\":}; id=${id%%[!0-9]*}
reply() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$1"; }
case "$line" in
*'"method":"initialize"'*) reply '"result":{"protocolVersion":1,"agentCapabilities":{}}' ;;
*'"method":"session/new"'*) reply "\"result\":{\"sessionId\":\"s1\",\"configOptions\":$(config)}" ;;
*'"method":"session/set_config_option"'*)
  value=${line#*\"value\":\"}; value=${value%%\"*}
  case "$line" in
    *'"configId":"provider"'*) backend=$value; [ $value = b ] && model=b1 ;;
    *'"configId":"model"'*) model=$value ;;
    *'"configId":"fast"'*) fast=$value ;;
  esac
  reply "\"result\":{\"configOptions\":$(config)}" ;;
*'"method":"session/prompt"'*) reply '"result":{"stopReason":"end_turn"}' ;;
esac
done"#;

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
    fake.act(cx, |ws, w, cx| {
        let message = TurnMessage::from("go".to_owned());
        assert!(ws.launch_turn(target, choice, message, Vec::new(), w, cx));
    });
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    let set = fake
        .requests("session/set_config_option")
        .iter()
        .map(|line| {
            let params = serde_json::from_str::<serde_json::Value>(line).unwrap();
            let text = |name: &str| params["params"][name].as_str().unwrap().to_owned();
            format!("{}={}", text("configId"), text("value"))
        })
        .collect();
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
