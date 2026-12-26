//! The adapter against a `muse serve` that answers from here. Cases follow T3
//! Code's `adapter.test.ts` and `protocol.test.ts`.

use std::collections::VecDeque;
use std::time::Instant;

use serde_json::{Value, json};

use super::{Adapter, COMPACT_TIMEOUT, Effect, REQUEST_TIMEOUT, START_TIMEOUT, adapter_args};

struct Rig {
    adapter: Adapter,
    now: Instant,
    /// Everything written to the client and to Muse.
    client: Vec<Value>,
    muse: Vec<Value>,
    /// Whether each Muse was started without its sandbox.
    spawned: Vec<bool>,
    kills: usize,
    /// Methods Muse does not answer.
    silent: Vec<&'static str>,
    session: String,
}

impl Rig {
    fn new() -> Self {
        Self {
            adapter: Adapter::default(),
            now: Instant::now(),
            client: Vec::new(),
            muse: Vec::new(),
            spawned: Vec::new(),
            kills: 0,
            silent: Vec::new(),
            session: String::new(),
        }
    }

    fn run(&mut self, effects: Vec<Effect>) {
        let mut queue = VecDeque::from(effects);
        while let Some(effect) = queue.pop_front() {
            match effect {
                Effect::Client(message) => self.client.push(message),
                Effect::Spawn { full_access } => self.spawned.push(full_access),
                Effect::Kill => self.kills += 1,
                Effect::Muse(message) => {
                    self.muse.push(message.clone());
                    let method = message["method"].as_str().unwrap_or_default();
                    if message["id"].is_null() || self.silent.contains(&method) || method.is_empty()
                    {
                        continue;
                    }
                    let result = match method {
                        "initialize" => json!({
                            "schema": {"version": 1}, "grantedCapabilities": ["sessionMcp"],
                        }),
                        "model/list" => json!({"providerId": "meta", "models": [
                            {"modelId": "muse-a", "displayLabel": "muse-a", "providerId": "meta", "isDefault": true},
                            {"modelId": "muse-b", "displayLabel": "B", "providerId": "meta"},
                        ]}),
                        "turn/start" => json!({"turnId": message["params"]["commandId"]}),
                        "session/compact" => json!({"status": "accepted"}),
                        "session/start" | "session/resume" => {
                            json!({"session": {"sessionId": message["params"]["sessionId"]}})
                        }
                        _ => json!({}),
                    };
                    let reply = json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
                    queue.extend(self.adapter.muse_line(&reply.to_string(), self.now));
                }
            }
        }
    }

    fn send(&mut self, message: Value) {
        let effects = self.adapter.client_line(&message.to_string(), self.now);
        self.run(effects);
    }

    fn request(&mut self, id: u64, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    }

    /// A notification of Muse about the open session.
    fn notify(&mut self, method: &str, mut params: Value) {
        params["sessionId"] = self.session.clone().into();
        let message = json!({"jsonrpc": "2.0", "method": method, "params": params});
        let effects = self.adapter.muse_line(&message.to_string(), self.now);
        self.run(effects);
    }

    fn open() -> Self {
        let mut rig = Self::new();
        rig.request(
            1,
            "initialize",
            json!({"clientCapabilities": {"subagents": {}}}),
        );
        rig.request(
            2,
            "session/new",
            json!({"cwd": "/nowhere", "mcpServers": [
                {"name": "tools", "command": "/bin/tools", "args": ["mcp"], "env": [{"name": "K", "value": "v"}]},
                {"type": "sse", "name": "old", "url": "http://x", "headers": []},
            ]}),
        );
        rig.session = rig.reply(2)["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
        rig
    }

    /// An open session with a prompt running; returns the turn's id.
    fn turn() -> (Self, String) {
        let mut rig = Self::open();
        let turn = rig.prompt(3, "hello");
        (rig, turn)
    }

    fn prompt(&mut self, id: u64, text: &str) -> String {
        self.request(
            id,
            "session/prompt",
            json!({"prompt": [{"type": "text", "text": text}]}),
        );
        self.sent("turn/start")["commandId"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    fn complete(&mut self, turn: &str) {
        self.notify(
            "turn/completed",
            json!({"turnId": turn, "terminal": "completed"}),
        );
    }

    /// The params of the last request or notification of `method` to Muse.
    fn sent(&self, method: &str) -> Value {
        self.muse
            .iter()
            .rev()
            .find(|m| m["method"] == method)
            .map_or(Value::Null, |m| m["params"].clone())
    }

    fn reply(&self, id: u64) -> Value {
        self.client
            .iter()
            .find(|m| m["id"] == id && m.get("method").is_none())
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn updates(&self, kind: &str) -> Vec<Value> {
        self.client
            .iter()
            .map(|m| m["params"]["update"].clone())
            .filter(|u| u["sessionUpdate"] == kind)
            .collect()
    }

    fn texts(&self, kind: &str) -> String {
        self.updates(kind)
            .iter()
            .filter_map(|u| u["content"]["text"].as_str())
            .collect()
    }

    fn asked(&self, method: &str) -> Value {
        self.client
            .iter()
            .rev()
            .find(|m| m["method"] == method)
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn tick(&mut self, after: std::time::Duration) {
        self.now += after;
        let effects = self.adapter.tick(self.now);
        self.run(effects);
    }
}

fn item(id: &str, revision: u64, kind: &str, more: Value) -> Value {
    let mut item =
        json!({"itemId": id, "revision": revision, "kind": kind, "status": "inProgress"});
    for (key, value) in more.as_object().into_iter().flatten() {
        item[key] = value.clone();
    }
    json!({"item": item})
}

#[test]
fn a_new_session_offers_models_reasoning_modes_and_compact() {
    let rig = Rig::open();
    assert_eq!(rig.reply(1)["result"]["protocolVersion"], 1);
    let result = &rig.reply(2)["result"];
    assert_eq!(result["models"]["currentModelId"], "muse-a");
    assert_eq!(result["models"]["availableModels"][0]["name"], "Muse A");
    assert_eq!(result["modes"]["availableModes"][1]["id"], "auto");
    assert_eq!(result["configOptions"][0]["currentValue"], "high");
    assert_eq!(
        rig.updates("available_commands_update")[0]["availableCommands"][0]["name"],
        "compact"
    );
    // A UUIDv7.
    assert_eq!(rig.session.len(), 36);
    assert_eq!(&rig.session[14..15], "7");
    assert_eq!(rig.spawned, [false]);
    assert_eq!(rig.sent("session/start"), Value::Null);
    assert!(rig.muse.iter().any(|m| m["method"] == "initialized"));
}

#[test]
fn a_turn_starts_the_session_and_streams_text_reasoning_and_tools() {
    let (mut rig, turn) = Rig::turn();
    let start = rig.sent("session/start");
    assert_eq!(start["sessionId"], rig.session);
    assert_eq!(start["approvalMode"], "promptUnmatched");
    assert_eq!(start["permissionProfile"], ":ask-me");
    assert_eq!(start["modelId"], "muse-a");
    assert_eq!(start["config"]["mcpServers"]["tools"]["env"]["K"], "v");
    assert!(start["config"]["mcpServers"].get("old").is_none());
    let sent = rig.sent("turn/start");
    assert_eq!(sent["ifBusy"], "queue");
    assert_eq!(sent["reasoningEffort"], "high");
    assert_eq!(sent["displayText"], "hello");
    assert_eq!(sent["workspaceRoots"], json!(["/nowhere"]));

    rig.notify("item/started", item("r", 1, "reasoning", json!({})));
    rig.notify(
        "item/delta",
        json!({"itemId": "r", "delta": "think", "field": "summary.0"}),
    );
    rig.notify(
        "item/delta",
        json!({"itemId": "r", "delta": "more", "field": "summary.1"}),
    );
    rig.notify("item/started", item("m", 1, "agentMessage", json!({})));
    rig.notify(
        "item/delta",
        json!({"itemId": "m", "delta": "Hel", "field": "text"}),
    );
    rig.notify(
        "item/completed",
        item(
            "m",
            2,
            "agentMessage",
            json!({"text": "Hello", "status": "completed"}),
        ),
    );
    rig.notify(
        "item/completed",
        item(
            "n",
            1,
            "agentMessage",
            json!({"text": "Bye", "status": "completed"}),
        ),
    );
    rig.notify(
        "item/started",
        item(
            "c",
            1,
            "toolCall",
            json!({"tool": "bash", "args": "{\"command\":\"ls\"}"}),
        ),
    );
    rig.notify(
        "item/delta",
        json!({"itemId": "c", "delta": "a.txt", "field": "output"}),
    );
    rig.tick(std::time::Duration::from_millis(60));
    rig.notify(
        "item/completed",
        item("c", 2, "toolCall", json!({"status": "completed"})),
    );
    // A stale revision, another turn's item and the plan tool are not shown.
    rig.notify("item/updated", item("c", 2, "toolCall", json!({})));
    rig.notify(
        "item/started",
        item(
            "x",
            1,
            "agentMessage",
            json!({"turnId": "else", "text": "no"}),
        ),
    );
    rig.notify(
        "item/started",
        item("p", 1, "toolCall", json!({"tool": "write_todos"})),
    );
    rig.notify(
        "session/todoListChanged",
        json!({"items": [{"text": "one", "status": "inProgress"}, {"text": "no", "status": "cancelled"}]}),
    );
    rig.notify(
        "session/contextUsage",
        json!({"usedTokens": 10, "windowTokens": 100}),
    );
    rig.complete(&turn);

    assert_eq!(rig.texts("agent_thought_chunk"), "think\nmore");
    assert_eq!(rig.texts("agent_message_chunk"), "Hello\n\nBye");
    assert_eq!(rig.updates("tool_call").len(), 1);
    let updates = rig.updates("tool_call_update");
    assert_eq!(updates[0]["content"][0]["content"]["text"], "a.txt");
    assert_eq!(updates.last().unwrap()["status"], "completed");
    assert_eq!(updates.last().unwrap()["title"], "ls");
    assert_eq!(
        rig.updates("plan")[0]["entries"].as_array().unwrap().len(),
        1
    );
    assert_eq!(rig.updates("usage_update")[0]["size"], 100);
    assert_eq!(rig.reply(3)["result"]["stopReason"], "end_turn");
}

#[test]
fn only_full_access_drops_the_sandbox_and_an_unknown_mode_is_supervised() {
    let mut rig = Rig::open();
    rig.request(3, "session/set_mode", json!({"modeId": "full-access"}));
    let turn = rig.prompt(4, "go");
    assert_eq!(rig.spawned, [false, true]);
    assert_eq!(rig.kills, 1);
    assert_eq!(rig.sent("session/start")["approvalMode"], "allowAll");
    assert_eq!(
        rig.sent("session/start")["permissionProfile"],
        ":unrestricted"
    );
    rig.complete(&turn);

    rig.request(5, "session/set_mode", json!({"modeId": "yolo"}));
    assert_eq!(rig.reply(5)["error"]["code"], -32602);
    rig.prompt(6, "again");
    assert_eq!(rig.spawned, [false, true, false]);
    let resume = rig.sent("session/resume");
    assert_eq!(resume["permissionProfile"], ":ask-me");
    assert_eq!(resume["excludeItems"], true);
    assert_eq!(
        rig.sent("session/setApprovalMode")["mode"],
        "promptUnmatched"
    );
}

#[test]
fn a_stricter_mode_holds_at_once_during_a_turn() {
    let mut rig = Rig::open();
    rig.request(3, "session/set_mode", json!({"modeId": "full-access"}));
    let turn = rig.prompt(4, "go");
    rig.request(5, "session/set_mode", json!({"modeId": "auto"}));
    assert_eq!(
        rig.sent("session/setApprovalMode")["mode"],
        "promptUnmatched"
    );
    rig.complete(&turn);
    rig.prompt(6, "next");
    assert_eq!(rig.spawned, [false, true, false]);
    assert_eq!(
        rig.sent("session/resume")["permissionProfile"],
        ":auto-review"
    );
}

#[test]
fn a_failed_mode_switch_ends_the_turn_instead_of_running_looser() {
    let (mut rig, _) = Rig::turn();
    let first = rig.sent("turn/start");
    rig.complete(first["commandId"].as_str().unwrap());
    rig.request(4, "session/set_mode", json!({"modeId": "auto"}));
    rig.silent = vec!["session/setApprovalMode"];
    rig.prompt(5, "next");
    let starts = rig
        .muse
        .iter()
        .filter(|m| m["method"] == "turn/start")
        .count();
    assert_eq!(starts, 1);
    rig.tick(REQUEST_TIMEOUT);
    assert!(
        rig.reply(5)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("session/setApprovalMode")
    );
}

#[test]
fn a_picked_model_and_effort_are_sent() {
    let mut rig = Rig::open();
    rig.request(3, "session/set_model", json!({"modelId": "muse-b"}));
    rig.request(
        4,
        "session/set_config_option",
        json!({"configId": "reasoning_effort", "value": "low"}),
    );
    assert_eq!(
        rig.reply(4)["result"]["configOptions"][0]["currentValue"],
        "low"
    );
    let turn = rig.prompt(5, "go");
    assert_eq!(rig.sent("session/start")["modelId"], "muse-b");
    assert_eq!(rig.sent("turn/start")["reasoningEffort"], "low");
    rig.complete(&turn);
    rig.request(6, "session/set_model", json!({"modelId": "default"}));
    rig.prompt(7, "again");
    assert_eq!(rig.sent("session/setModel")["model"]["modelId"], "muse-a");
}

fn approval(requirement: u64) -> Value {
    json!({
        "approvalId": "a", "itemId": "c", "turnId": "t",
        "currentRequirementId": {"approvalId": "a", "sourceIndex": requirement},
        "subject": {"kind": "shell", "command": "rm x"}, "toolName": "bash",
        "availableChoices": [
            {"choiceId": "yes", "label": "Yes", "decision": "approved", "scope": "once"},
            {"choiceId": "stop", "label": "Stop", "decision": "abort", "scope": "once"},
        ],
    })
}

#[test]
fn approvals_offer_musess_choices_and_answer_the_current_requirement() {
    let (mut rig, _) = Rig::turn();
    rig.notify("approval/requested", approval(0));
    rig.notify("approval/requested", approval(0));
    let asked = rig.asked("session/request_permission");
    assert_eq!(asked["params"]["toolCall"]["title"], "rm x");
    assert_eq!(asked["params"]["toolCall"]["kind"], "execute");
    assert_eq!(asked["params"]["options"].as_array().unwrap().len(), 2);
    assert_eq!(asked["id"], "muse-1");
    rig.send(
        json!({"id": "muse-1", "result": {"outcome": {"outcome": "selected", "optionId": "yes"}}}),
    );
    assert_eq!(rig.sent("approval/decide")["choiceId"], "yes");
    assert_eq!(
        rig.sent("approval/decide")["requirementId"]["sourceIndex"],
        0
    );
    // A further stage asks again; an answer that was not offered is a no.
    rig.notify("approval/updated", approval(1));
    rig.send(
        json!({"id": "muse-2", "result": {"outcome": {"outcome": "selected", "optionId": "root"}}}),
    );
    assert_eq!(rig.sent("approval/decide")["choiceId"], "stop");
    assert_eq!(
        rig.sent("approval/decide")["requirementId"]["sourceIndex"],
        1
    );
}

#[test]
fn questions_become_a_form_and_their_answers_go_back() {
    let (mut rig, _) = Rig::turn();
    let questions = json!([
        {"id": "one", "header": "H", "question": "Which?", "selection": {"mode": "single"},
         "options": [{"label": "A", "description": "first"}]},
        {"id": "many", "header": "M", "question": "Which ones?", "selection": {"mode": "multiple"},
         "options": [{"label": "B", "description": ""}]},
    ]);
    rig.notify(
        "userInput/requested",
        json!({"userInputId": "u", "questions": questions}),
    );
    let asked = rig.asked("elicitation/create");
    let schema = &asked["params"]["requestedSchema"];
    assert_eq!(schema["properties"]["one"]["oneOf"][0]["const"], "A");
    assert_eq!(schema["properties"]["many"]["type"], "array");
    assert_eq!(schema["required"], json!(["one", "many"]));
    rig.send(
        json!({"id": asked["id"], "result": {"action": "accept", "content": {
            "one": "my own", "many": ["B"], "many__other": "and C",
        }}}),
    );
    assert_eq!(
        rig.sent("userInput/answer")["answers"],
        json!([
            {"questionId": "one", "freeText": "my own"},
            {"questionId": "many", "selectedLabels": ["B"], "note": "and C"},
        ])
    );
    rig.notify(
        "userInput/requested",
        json!({"userInputId": "v", "questions": questions}),
    );
    let asked = rig.asked("elicitation/create");
    rig.notify("userInput/settled", json!({"userInputId": "v"}));
    assert_eq!(
        rig.asked("$/cancel_request")["params"]["requestId"],
        asked["id"]
    );
}

#[test]
fn stop_interrupts_and_a_silent_muse_is_ended() {
    let (mut rig, turn) = Rig::turn();
    rig.notify("turn/started", json!({"turnId": "queued"}));
    rig.send(json!({"method": "session/cancel", "params": {}}));
    let interrupted: Vec<Value> = rig
        .muse
        .iter()
        .filter(|m| m["method"] == "turn/interrupt")
        .map(|m| m["params"]["turnId"].clone())
        .collect();
    assert_eq!(interrupted, [json!("queued"), json!(turn)]);
    rig.tick(REQUEST_TIMEOUT);
    assert_eq!(rig.reply(3)["result"]["stopReason"], "cancelled");
    assert_eq!(rig.kills, 1);
}

/// An open session with `/compact` running; returns the command's id.
fn compacting() -> (Rig, String) {
    let mut rig = Rig::open();
    rig.request(
        3,
        "session/prompt",
        json!({"prompt": [{"type": "text", "text": "/compact"}]}),
    );
    let command = rig.sent("session/compact")["commandId"]
        .as_str()
        .unwrap()
        .to_owned();
    (rig, command)
}

fn compaction(status: &str, outcome: &str) -> Value {
    item(
        "z",
        1,
        "compaction",
        json!({"turnId": "latest", "status": status, "outcome": outcome}),
    )
}

#[test]
fn compact_ends_with_its_item_and_not_with_a_turn() {
    let (mut rig, command) = compacting();
    assert_eq!(rig.sent("turn/start"), Value::Null);
    rig.complete(&command);
    assert_eq!(rig.reply(3), Value::Null);
    rig.notify("item/completed", compaction("completed", "compacted"));
    assert_eq!(rig.reply(3)["result"]["stopReason"], "end_turn");
    assert_eq!(rig.updates("tool_call")[0]["title"], "Context compacted");
}

#[test]
fn a_compaction_that_fails_or_is_cancelled_says_so() {
    for (status, outcome) in [("failed", "failed"), ("completed", "noop")] {
        let (mut rig, _) = compacting();
        rig.notify("item/completed", compaction(status, outcome));
        assert!(rig.reply(3)["error"].is_object(), "{status} {outcome}");
    }
    let (mut rig, _) = compacting();
    rig.notify("item/completed", compaction("cancelled", "cancelled"));
    assert_eq!(rig.reply(3)["result"]["stopReason"], "cancelled");
}

#[test]
fn a_compaction_of_a_held_turn_still_ends_the_command() {
    let (mut rig, turn) = Rig::turn();
    rig.complete(&turn);
    rig.notify("turn/started", json!({"turnId": "latest"}));
    rig.request(
        4,
        "session/prompt",
        json!({"prompt": [{"type": "text", "text": "/compact"}]}),
    );
    rig.notify("item/completed", compaction("completed", "compacted"));
    assert_eq!(rig.reply(4)["result"]["stopReason"], "end_turn");
}

#[test]
fn a_compaction_muse_never_finishes_has_a_deadline() {
    let (mut rig, _) = compacting();
    rig.tick(COMPACT_TIMEOUT);
    assert!(rig.reply(3)["error"].is_object());
    assert_eq!(rig.kills, 1);
}

#[test]
fn a_signed_out_turn_says_how_to_sign_in() {
    let (mut rig, turn) = Rig::turn();
    rig.notify(
        "turn/completed",
        json!({"turnId": turn, "terminal": "failed", "error": {"kind": "authRequired", "message": "no key"}}),
    );
    let error = &rig.reply(3)["error"];
    assert_eq!(error["code"], -32000);
    assert!(error["message"].as_str().unwrap().contains("muse login"));
}

#[test]
fn a_used_up_limit_names_when_it_resets() {
    let (mut rig, turn) = Rig::turn();
    let later = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64)
        + 3_600_000;
    rig.notify(
        "usage/changed",
        json!({"window": {"usedPercent": 100, "resetsAtMs": later}}),
    );
    rig.notify(
        "turn/completed",
        json!({"turnId": turn, "terminal": "failed", "error": {"message": "429 quota exceeded"}}),
    );
    let message = rig.reply(3)["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        message.starts_with("Muse usage limit reached: 429 quota exceeded"),
        "{message}"
    );
    assert!(message.ends_with("Resets in 60 minutes."), "{message}");
}

#[test]
fn retries_show_as_one_row_until_the_model_answers() {
    let (mut rig, turn) = Rig::turn();
    let retry = |attempt: u64| {
        json!({"turnId": turn, "attempt": attempt, "maxAttempts": 3, "retryDelayMs": 2000,
               "httpStatus": 529, "sourceRange": {"first": {"id": "s"}}})
    };
    rig.notify("turn/modelRetryScheduled", retry(1));
    rig.notify("turn/modelRetryScheduled", retry(2));
    rig.notify(
        "item/started",
        item("m", 1, "agentMessage", json!({"text": "ok"})),
    );
    let calls = rig.updates("tool_call");
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0]["title"],
        "Model request failed (HTTP 529). Retrying in 2s."
    );
    let last = rig.updates("tool_call_update").pop().unwrap();
    assert_eq!(last["status"], "completed");
}

#[test]
fn a_muse_that_dies_fails_the_turn_and_the_next_one_resumes() {
    let (mut rig, _) = Rig::turn();
    let effects = rig
        .adapter
        .muse_closed("Muse exited unexpectedly (1).", rig.now);
    rig.run(effects);
    assert!(
        rig.reply(3)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unexpectedly")
    );
    rig.prompt(4, "again");
    assert_eq!(rig.spawned.len(), 2);
    assert_eq!(rig.sent("session/resume")["sessionId"], rig.session);
}

#[test]
fn a_muse_that_never_answers_does_not_hang_the_client() {
    let mut rig = Rig::new();
    rig.silent = vec!["initialize"];
    rig.request(1, "initialize", json!({}));
    assert_eq!(rig.reply(1), Value::Null);
    rig.tick(START_TIMEOUT);
    assert!(rig.reply(1)["error"].is_object());
    assert_eq!(rig.kills, 1);
}

#[test]
fn a_protocol_muse_does_not_share_ends_it() {
    let (mut rig, _) = Rig::turn();
    let effects = rig.adapter.muse_line("not json", rig.now);
    rig.run(effects);
    assert!(rig.reply(3)["error"].is_object());
    assert_eq!(rig.kills, 1);
}

#[test]
fn resume_opens_the_session_without_its_history() {
    let mut rig = Rig::new();
    rig.request(1, "initialize", json!({}));
    rig.request(
        2,
        "session/resume",
        json!({"sessionId": "old", "cwd": "/nowhere"}),
    );
    assert_eq!(rig.sent("session/resume")["sessionId"], "old");
    assert_eq!(
        rig.sent("session/setApprovalMode")["mode"],
        "promptUnmatched"
    );
    assert_eq!(
        rig.reply(2)["result"]["modes"]["currentModeId"],
        "supervised"
    );
    assert_eq!(rig.reply(2)["result"].get("sessionId"), None);
}

#[test]
fn subagents_and_workflow_agents_are_sessions_of_their_own() {
    let (mut rig, turn) = Rig::turn();
    let agent = json!({"childSessionId": "kid", "role": "explore", "objective": "look"});
    rig.notify("item/started", item("s", 1, "subagent", agent));
    rig.complete(&turn);
    // It goes on after the turn.
    rig.notify(
        "item/completed",
        item(
            "s",
            2,
            "subagent",
            json!({"status": "completed", "finalSummary": "found"}),
        ),
    );
    let states = rig.updates("subagent_update");
    assert_eq!(states[0]["state"]["state"], "running");
    assert_eq!(states[1]["state"]["stopReason"], "end_turn");
    let messages = rig.updates("session_message");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["recipientSessionId"], "kid");
    assert_eq!(messages[1]["senderSessionId"], "kid");

    rig.prompt(4, "flow");
    rig.notify(
        "item/started",
        item(
            "w",
            1,
            "workflow",
            json!({"children": [{"childId": "1", "attempt": 1, "status": "running", "label": "Scan"}]}),
        ),
    );
    let last = rig.updates("subagent_update").pop().unwrap();
    assert_eq!(
        (last["sessionId"].as_str(), last["title"].as_str()),
        (Some("w:1"), Some("Scan"))
    );
}

#[test]
fn a_turn_muse_starts_by_itself_joins_the_next_prompt() {
    let (mut rig, turn) = Rig::turn();
    rig.complete(&turn);
    rig.notify("turn/started", json!({"turnId": "wake"}));
    rig.notify(
        "item/completed",
        item(
            "k",
            1,
            "agentMessage",
            json!({"turnId": "wake", "text": "done in the background", "status": "completed"}),
        ),
    );
    rig.complete("wake");
    assert_eq!(rig.texts("agent_message_chunk"), "");
    let next = rig.prompt(4, "and?");
    assert_eq!(rig.texts("agent_message_chunk"), "done in the background");
    assert_eq!(rig.reply(4), Value::Null);
    rig.complete(&next);
    assert_eq!(rig.reply(4)["result"]["stopReason"], "end_turn");
}

#[test]
fn a_mode_picked_while_the_session_starts_holds_before_the_turn() {
    let mut rig = Rig::open();
    rig.request(3, "session/set_mode", json!({"modeId": "auto"}));
    rig.silent = vec!["session/start"];
    rig.request(
        4,
        "session/prompt",
        json!({"prompt": [{"type": "text", "text": "go"}]}),
    );
    rig.request(5, "session/set_mode", json!({"modeId": "supervised"}));
    rig.silent.clear();
    let call = rig
        .muse
        .iter()
        .find(|m| m["method"] == "session/start")
        .unwrap();
    let answer = json!({"id": call["id"], "result": {"session": {"sessionId": rig.session}}});
    let effects = rig.adapter.muse_line(&answer.to_string(), rig.now);
    rig.run(effects);
    assert_eq!(rig.spawned, [false, false]);
    assert_eq!(rig.sent("session/resume")["permissionProfile"], ":ask-me");
    let turns: Vec<_> = rig
        .muse
        .iter()
        .filter(|m| m["method"] == "turn/start")
        .collect();
    assert_eq!(turns.len(), 1);
}

#[test]
fn an_answer_to_an_earlier_stage_decides_nothing() {
    let (mut rig, _) = Rig::turn();
    rig.notify("approval/requested", approval(0));
    rig.notify("approval/updated", approval(1));
    assert_eq!(
        rig.asked("$/cancel_request")["params"]["requestId"],
        "muse-1"
    );
    assert_eq!(rig.asked("session/request_permission")["id"], "muse-2");
    let yes = json!({"outcome": {"outcome": "selected", "optionId": "yes"}});
    rig.send(json!({"id": "muse-1", "result": yes}));
    assert_eq!(rig.sent("approval/decide"), Value::Null);
    rig.send(json!({"id": "muse-2", "result": yes}));
    assert_eq!(
        rig.sent("approval/decide")["requirementId"]["sourceIndex"],
        1
    );
}

#[test]
fn an_approval_muse_settles_itself_is_taken_back() {
    let (mut rig, _) = Rig::turn();
    rig.notify("approval/requested", approval(0));
    rig.notify("approval/resolved", json!({"approvalId": "a"}));
    assert_eq!(
        rig.asked("$/cancel_request")["params"]["requestId"],
        "muse-1"
    );
    rig.send(json!({"id": "muse-1", "error": {"code": -32800, "message": "cancelled"}}));
    assert_eq!(rig.sent("approval/decide"), Value::Null);
}

#[test]
fn every_turn_started_between_prompts_is_shown_in_order() {
    let (mut rig, turn) = Rig::turn();
    rig.complete(&turn);
    for (turn, id) in [("first", "k"), ("second", "l")] {
        rig.notify("turn/started", json!({"turnId": turn}));
        rig.notify(
            "item/completed",
            item(
                id,
                1,
                "agentMessage",
                json!({"turnId": turn, "text": turn, "status": "completed"}),
            ),
        );
        rig.complete(turn);
    }
    rig.prompt(4, "and?");
    assert_eq!(rig.texts("agent_message_chunk"), "first\n\nsecond");
}

#[test]
fn a_session_muse_cannot_stream_is_refused() {
    for result in [
        json!({"session": {"sessionId": "old"}, "history": {"noneReason": "projectionUnavailable"}}),
        json!({"session": {"sessionId": "another"}}),
    ] {
        let mut rig = Rig::new();
        rig.silent = vec!["session/resume"];
        rig.request(1, "initialize", json!({}));
        rig.request(
            2,
            "session/resume",
            json!({"sessionId": "old", "cwd": "/nowhere"}),
        );
        let call = rig
            .muse
            .iter()
            .find(|m| m["method"] == "session/resume")
            .unwrap();
        let answer = json!({"id": call["id"], "result": result});
        let effects = rig.adapter.muse_line(&answer.to_string(), rig.now);
        rig.run(effects);
        assert!(rig.reply(2)["error"].is_object(), "{result}");
        assert_eq!(rig.kills, 1);
    }
}

#[test]
fn a_view_that_stops_ends_the_turn_with_an_error() {
    let (mut rig, _) = Rig::turn();
    rig.notify(
        "session/viewHealthChanged",
        json!({"health": "unavailable", "noneReason": "projectionUnavailable"}),
    );
    let message = rig.reply(3)["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(message.contains("live view"), "{message}");
}

#[test]
fn every_form_of_the_adapter_command_stays_out_of_the_app() {
    let args = |list: &[&str]| {
        list.iter()
            .map(Into::into)
            .collect::<Vec<std::ffi::OsString>>()
    };
    assert_eq!(adapter_args(&args(&[])), None);
    assert_eq!(adapter_args(&args(&["app", "agent-adapter"])), None);
    let none = args(&[]);
    for other in [&["agent-adapter"][..], &["agent-adapter", "other", "x"]] {
        assert_eq!(adapter_args(&args(other)), Some(&none[..]), "{other:?}");
    }
    assert_eq!(
        adapter_args(&args(&["agent-adapter", "muse", "muse", "-v"])),
        Some(&args(&["muse", "-v"])[..])
    );
    assert_eq!(super::run(&none), 2);
}

/// The last request of `method` is refused.
fn refuse(rig: &mut Rig, method: &str, data: Value) {
    let id = rig
        .muse
        .iter()
        .rev()
        .find(|m| m["method"] == method)
        .unwrap()["id"]
        .clone();
    let message = json!({"jsonrpc": "2.0", "id": id,
        "error": {"code": -32057, "message": "no thanks", "data": data}});
    let effects = rig.adapter.muse_line(&message.to_string(), rig.now);
    rig.run(effects);
}

#[test]
fn a_question_that_needs_an_answer_is_never_sent_in_part() {
    let (mut rig, _) = Rig::turn();
    let questions = json!([
        {"id": "one", "header": "H", "question": "Which?", "options": [{"label": "A"}]},
        {"id": "many", "header": "M", "question": "Which ones?",
         "selection": {"mode": "multiple"}, "options": [{"label": "B"}]},
    ]);
    let request = json!({"userInputId": "u", "questions": questions});
    rig.notify("userInput/requested", request.clone());
    let asked = rig.asked("elicitation/create");
    // The card cannot go without it; words alone are enough for either.
    let (_, crate::elicitation::Elicitation::Form(form)) =
        crate::elicitation::parse(Some(&asked["params"])).unwrap()
    else {
        panic!("not a form");
    };
    let answer = |chosen: &[&str], text: Option<&str>| crate::elicitation::Answer {
        chosen: chosen.iter().map(|c| (*c).to_owned()).collect(),
        text: text.map(str::to_owned),
    };
    let mut answers = crate::elicitation::Answers::new();
    answers.insert("one".into(), answer(&[], Some("neither")));
    assert!(form.content(&answers).is_none());
    answers.insert("many".into(), answer(&[], Some("mine")));
    let content = form.content(&answers).unwrap();
    assert_eq!(content["one"], "neither");
    assert_eq!(content["many__other"], "mine");
    rig.send(json!({"id": asked["id"], "result": {"action": "accept", "content": {"one": "A"}}}));
    assert_eq!(rig.sent("userInput/answer"), Value::Null);
    assert_eq!(rig.sent("userInput/cancel")["userInputId"], "u");
    // Reported again after the answer, it opens no second card.
    let shown = |rig: &Rig| {
        let asks = rig.client.iter();
        asks.filter(|m| m["method"] == "elicitation/create").count()
    };
    let before = shown(&rig);
    rig.notify("userInput/requested", request);
    assert_eq!(shown(&rig), before);
    // Nothing to show is no reason to leave Muse waiting.
    rig.notify(
        "userInput/requested",
        json!({"userInputId": "empty", "questions": []}),
    );
    assert_eq!(rig.sent("userInput/cancel")["userInputId"], "empty");
}

#[test]
fn a_refused_answer_ends_the_turn_with_muses_message() {
    let (mut rig, _) = Rig::turn();
    rig.silent = vec!["approval/decide"];
    rig.notify("approval/requested", approval(0));
    rig.send(
        json!({"id": "muse-1", "result": {"outcome": {"outcome": "selected", "optionId": "yes"}}}),
    );
    refuse(
        &mut rig,
        "approval/decide",
        json!({"kind": "approvalChoiceInvalid"}),
    );
    let said = rig.reply(3)["error"]["message"].clone();
    assert!(said.as_str().unwrap().contains("no thanks"), "{said}");
    assert_eq!(rig.kills, 1);

    let (mut rig, _) = Rig::turn();
    rig.silent = vec!["userInput/cancel"];
    rig.notify(
        "userInput/requested",
        json!({"userInputId": "u", "questions": [{"id": "q", "question": "?"}]}),
    );
    let asked = rig.asked("elicitation/create");
    rig.send(json!({"id": asked["id"], "result": {"action": "decline"}}));
    refuse(&mut rig, "userInput/cancel", json!({"kind": "internal"}));
    assert!(rig.reply(3)["error"].is_object());

    // Muse settled it first: nothing waits, so the turn goes on.
    let (mut rig, turn) = Rig::turn();
    rig.silent = vec!["approval/decide"];
    rig.notify("approval/requested", approval(0));
    rig.send(
        json!({"id": "muse-1", "result": {"outcome": {"outcome": "selected", "optionId": "yes"}}}),
    );
    refuse(
        &mut rig,
        "approval/decide",
        json!({"kind": "approvalAlreadyResolved"}),
    );
    rig.complete(&turn);
    assert_eq!(rig.reply(3)["result"]["stopReason"], "end_turn");
}

#[test]
fn a_lost_start_answer_resumes_the_session() {
    let mut rig = Rig::open();
    rig.silent = vec!["session/start"];
    rig.prompt(3, "hello");
    rig.tick(REQUEST_TIMEOUT);
    assert!(rig.reply(3)["error"].is_object());
    rig.prompt(4, "again");
    refuse(
        &mut rig,
        "session/start",
        json!({"kind": "commandRejected", "reason": "session_id_conflict"}),
    );
    assert_eq!(rig.sent("session/resume")["sessionId"], rig.session);
    let turn = rig.sent("turn/start")["commandId"].clone();
    rig.complete(turn.as_str().unwrap());
    assert_eq!(rig.reply(4)["result"]["stopReason"], "end_turn");
}

#[test]
fn a_late_update_of_a_settled_approval_asks_nothing() {
    let (mut rig, _) = Rig::turn();
    rig.notify("approval/updated", approval(0));
    assert_eq!(rig.asked("session/request_permission"), Value::Null);
    rig.notify("approval/requested", approval(0));
    rig.notify("approval/resolved", json!({"approvalId": "a"}));
    rig.notify("approval/updated", approval(1));
    assert_eq!(rig.asked("session/request_permission")["id"], "muse-1");
}

#[test]
fn a_turn_started_while_compacting_is_held_for_the_next_prompt() {
    let (mut rig, _) = compacting();
    rig.notify("turn/started", json!({"turnId": "bg"}));
    rig.notify(
        "item/completed",
        item(
            "m",
            1,
            "agentMessage",
            json!({"turnId": "bg", "status": "completed", "text": "from behind"}),
        ),
    );
    rig.notify("item/completed", compaction("completed", "compacted"));
    assert_eq!(rig.reply(3)["result"]["stopReason"], "end_turn");
    assert_eq!(rig.texts("agent_message_chunk"), "");
    rig.prompt(4, "next");
    assert_eq!(rig.texts("agent_message_chunk"), "from behind");
}

#[test]
fn a_mode_picked_during_a_turn_holds_from_the_next_one() {
    let mut rig = Rig::open();
    rig.request(4, "session/set_mode", json!({"modeId": "auto"}));
    let turn = rig.prompt(3, "hello");
    rig.request(5, "session/set_mode", json!({"modeId": "supervised"}));
    assert_eq!(rig.kills, 0);
    rig.complete(&turn);
    rig.prompt(6, "again");
    assert_eq!(rig.kills, 1);
    assert_eq!(rig.sent("session/resume")["permissionProfile"], ":ask-me");
}

#[test]
fn a_question_that_outlives_its_muse_is_shown_again() {
    let ask = |rig: &mut Rig| {
        rig.notify(
            "userInput/requested",
            json!({"userInputId": "u", "questions": [{"id": "q", "question": "?"}]}),
        );
        let asks = rig.client.iter();
        asks.filter(|m| m["method"] == "elicitation/create").count()
    };

    // Stop on `/compact` ends Muse with the question open.
    let (mut rig, _) = compacting();
    assert_eq!(ask(&mut rig), 1);
    rig.send(json!({"method": "session/cancel", "params": {}}));
    assert_eq!(rig.kills, 1);
    let question = rig.asked("elicitation/create")["id"].clone();
    let taken_back = rig.asked("$/cancel_request")["params"]["requestId"].clone();
    assert_eq!(taken_back, question);
    rig.prompt(4, "on");
    assert_eq!(ask(&mut rig), 2);

    // So does a mode picked for the next prompt.
    let (mut rig, turn) = Rig::turn();
    assert_eq!(ask(&mut rig), 1);
    rig.complete(&turn);
    rig.request(5, "session/set_mode", json!({"modeId": "auto"}));
    rig.prompt(6, "on");
    assert_eq!(rig.kills, 1);
    assert_eq!(ask(&mut rig), 2);
}
