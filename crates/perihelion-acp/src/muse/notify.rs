//! What `muse serve` reports on its own, as ACP updates and requests, and the
//! client's answers to those requests.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::items::{self, Decision, text_of};
use super::{Adapter, Ask, Effect, NO_VIEW, Then, failure, io};

/// How often a running command's output is sent on.
const OUTPUT_PAUSE: Duration = Duration::from_millis(50);
/// Most items followed at once, and most kept of a turn Muse started by itself.
const MAX_ITEMS: usize = 5000;
const MAX_WAKES: usize = 16;
const MAX_HELD: usize = 2000;
const MAX_HELD_BYTES: usize = 4 * 1024 * 1024;
/// Muse's limit for a typed answer.
const MAX_FREE_TEXT: usize = 500;

struct Seen {
    item: Value,
    revision: u64,
    /// Bytes of a message or a thought already sent.
    sent: usize,
    shown: bool,
    prompted: bool,
    reported: bool,
}

/// The turns Muse started while no prompt was waiting, with what they said in
/// the order it came; they join the next one.
#[derive(Default)]
struct Wake {
    turns: Vec<String>,
    events: Vec<(String, Value)>,
    bytes: usize,
}

#[derive(Default)]
pub(super) struct Feed {
    items: HashMap<String, Seen>,
    /// The message the last text belonged to.
    message: Option<String>,
    /// The retry notice still shown as running.
    retry: Option<String>,
    wake: Option<Wake>,
    /// Commands with output not yet sent.
    dirty: Vec<String>,
    flush_at: Option<Instant>,
    /// Open approvals by id, as last reported.
    approvals: HashMap<String, Value>,
    /// Questions shown so far; one that is reported again is not asked twice.
    questions: HashSet<String>,
}

impl Feed {
    pub(super) fn due(&self) -> Option<Instant> {
        self.flush_at
    }
}

impl Adapter {
    pub(super) fn notification(&mut self, method: &str, params: &Value, now: Instant) {
        if method == "usage/changed" {
            self.usage = Some(params.clone());
            return;
        }
        let ours = self.session.as_ref().map(|s| s.id.as_str());
        if ours.is_none() || params["sessionId"].as_str() != ours {
            return;
        }
        if self.hold(method, params) {
            return;
        }
        match method {
            "turn/started" => {
                if let Some(id) = text_of(params, "turnId")
                    && let Some(turn) = self.turn.as_mut()
                    && turn.id != id
                    && !turn.joined.iter().any(|j| j == id)
                {
                    turn.joined.push(id.to_owned());
                }
            }
            "turn/completed" => self.turn_completed(params),
            "turn/retryScheduled" | "turn/modelRetryScheduled" => self.retry(params),
            "item/started" | "item/updated" | "item/completed" => {
                self.item(&params["item"], method == "item/completed")
            }
            "item/delta" => self.delta(params, now),
            "approval/request" | "approval/requested" => self.approval(params),
            // A late update of a settled approval must not open a new card.
            "approval/updated" => {
                if text_of(params, "approvalId")
                    .is_some_and(|id| self.feed.approvals.contains_key(id))
                {
                    self.approval(params);
                }
            }
            "approval/resolved" => {
                if let Some(id) = text_of(params, "approvalId") {
                    self.feed.approvals.remove(id);
                    // Muse settled it itself: the card is of no use.
                    self.close_asks(
                        |ask| matches!(ask, Ask::Approval { id: open, .. } if open == id),
                    );
                }
            }
            "userInput/request" | "userInput/requested" => self.question(params, now),
            "userInput/settled" => self.settled(params),
            "session/todoListChanged" => {
                let entries: Vec<Value> = params["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|todo| {
                        let content = text_of(todo, "text")?.trim();
                        let status = match todo["status"].as_str() {
                            Some("cancelled") => return None,
                            Some("completed") => "completed",
                            Some("inProgress") => "in_progress",
                            _ => "pending",
                        };
                        (!content.is_empty()).then(|| {
                            json!({"content": items::cut(content, 4096, false), "status": status, "priority": "medium"})
                        })
                    })
                    .take(200)
                    .collect();
                self.say(json!({"sessionUpdate": "plan", "entries": entries}));
            }
            "session/contextUsage" => {
                if let Some(used) = params["usedTokens"].as_u64() {
                    let size = params["windowTokens"].as_u64().unwrap_or(0);
                    self.say(json!({"sessionUpdate": "usage_update", "used": used, "size": size}));
                }
            }
            "session/viewHealthChanged" => {
                if params["health"] == "unavailable" {
                    self.fail_host(NO_VIEW);
                }
            }
            "view/gap" => {
                self.fail_host("Muse skipped part of the conversation. Send the message again.")
            }
            _ => {}
        }
    }

    /// Keeps what belongs to a turn nobody asked for yet. Questions go on at
    /// once: Muse waits for them.
    fn hold(&mut self, method: &str, params: &Value) -> bool {
        let turn = text_of(params, "turnId").or_else(|| text_of(&params["item"], "turnId"));
        // A compaction runs no turn of its own, so another one is held too.
        let waiting = self
            .turn
            .as_ref()
            .is_some_and(|t| t.sent && (!t.compact || turn == Some(t.id.as_str())));
        if method == "turn/started" && !waiting {
            if let Some(turn) = turn {
                let wake = self.feed.wake.get_or_insert_default();
                if wake.turns.len() < MAX_WAKES && !wake.turns.iter().any(|t| t == turn) {
                    wake.turns.push(turn.to_owned());
                }
            }
            return true;
        }
        // A compaction reports its end on the latest run, which can be a held one.
        let compacting = self.compacting(&params["item"]);
        let Some(wake) = self.feed.wake.as_mut() else {
            return false;
        };
        let held = turn.is_some_and(|turn| wake.turns.iter().any(|t| t == turn));
        let delta_of_held = method == "item/delta"
            && wake.events.iter().any(|(_, p)| {
                p.pointer("/item/itemId").is_some() && p["item"]["itemId"] == params["itemId"]
            });
        if method.starts_with("approval/")
            || method.starts_with("userInput/")
            || params["item"]["kind"] == "subagent"
            || compacting
            || !(held || delta_of_held)
        {
            return false;
        }
        let size = params.to_string().len();
        if method == "turn/completed"
            || (wake.events.len() < MAX_HELD && wake.bytes + size <= MAX_HELD_BYTES)
        {
            wake.bytes += size;
            wake.events.push((method.to_owned(), params.clone()));
        }
        true
    }

    /// Lets the held turn run as part of the prompt just sent.
    pub(super) fn replay_wake(&mut self) {
        if self.turn.as_ref().is_none_or(|t| t.compact) {
            return;
        }
        let Some(wake) = self.feed.wake.take() else {
            return;
        };
        if let Some(turn) = self.turn.as_mut() {
            turn.joined.extend(wake.turns);
        }
        let now = Instant::now();
        for (method, params) in wake.events {
            self.notification(&method, &params, now);
        }
    }

    fn turn_completed(&mut self, params: &Value) {
        let Some(id) = text_of(params, "turnId") else {
            return;
        };
        // A compaction ends with its item, not with a turn.
        let Some(turn) = self.turn.as_mut().filter(|t| t.sent && !t.compact) else {
            return;
        };
        if turn.id != id {
            turn.joined.retain(|joined| joined != id);
            return;
        }
        let cancelled = turn.cancel_by.is_some();
        match params["terminal"].as_str() {
            Some("completed") if !cancelled => self.finish_turn("end_turn"),
            Some("completed" | "cancelled") => self.finish_turn("cancelled"),
            _ if cancelled => self.finish_turn("cancelled"),
            _ => {
                let error = &params["error"];
                let message = text_of(error, "message")
                    .or_else(|| text_of(params, "reason"))
                    .unwrap_or("the turn failed");
                let message = items::cut(message, 4096, false);
                let quota = &error["quota"];
                if !quota.is_null() || items::is_usage_limit(message) {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
                    let resets = items::limit_resets_at(
                        self.usage.as_ref(),
                        quota["resetsAtMs"].as_f64(),
                        message,
                        now,
                    );
                    // Perihelion reads "resets in N minutes" to resume on time.
                    let when = resets.map_or_else(String::new, |at| {
                        let minutes = (at - now).unsigned_abs().div_ceil(60_000);
                        format!(" Resets in {minutes} minutes.")
                    });
                    self.fail_turn(
                        -32603,
                        &format!("Muse usage limit reached: {message}{when}"),
                    );
                } else {
                    let kind = error["kind"].as_str().unwrap_or_default();
                    let code = if items::is_signed_out(kind, message) {
                        -32000
                    } else {
                        -32603
                    };
                    self.fail_turn(code, &failure(code, message));
                }
            }
        }
    }

    fn retry(&mut self, params: &Value) {
        if self.turn.as_ref().is_none_or(|t| !t.sent) {
            return;
        }
        let attempt = params["attempt"].as_u64().unwrap_or(1);
        let open = self.feed.retry.clone().filter(|_| attempt > 1);
        let first = open.is_none();
        let id = open.unwrap_or_else(|| {
            let source = params.pointer("/sourceRange/first/id");
            format!(
                "retry:{}",
                source.and_then(Value::as_str).unwrap_or(&io::uuid_v7())
            )
        });
        let cause = text_of(params, "reason").map_or_else(
            || match (params["httpStatus"].as_u64(), text_of(params, "errorKind")) {
                (Some(status), _) => format!("Model request failed (HTTP {status})"),
                (None, Some(kind)) => format!("Model request failed ({kind})"),
                (None, None) => "Model request failed".to_owned(),
            },
            str::to_owned,
        );
        let seconds = params["retryDelayMs"].as_f64().unwrap_or(0.0) / 1000.0;
        let title = format!(
            "{}. Retrying in {}s.",
            items::cut(cause.trim_end_matches('.'), 300, false),
            seconds.ceil()
        );
        if !first {
            self.say(json!({
                "sessionUpdate": "tool_call_update", "toolCallId": id, "title": title,
            }));
            return;
        }
        self.end_retry("completed");
        self.say(json!({
            "sessionUpdate": "tool_call", "toolCallId": id, "title": title,
            "kind": "other", "status": "in_progress",
        }));
        self.feed.retry = Some(id);
    }

    fn end_retry(&mut self, status: &str) {
        if let Some(id) = self.feed.retry.take() {
            self.say(json!({
                "sessionUpdate": "tool_call_update", "toolCallId": id, "status": status,
            }));
        }
    }

    /// Items of a turn other than the prompt's are not the answer to it.
    fn belongs(&self, item: &Value) -> bool {
        let Some(turn) = self.turn.as_ref().filter(|t| t.sent) else {
            return false;
        };
        text_of(item, "turnId")
            .is_none_or(|id| id == turn.id || turn.joined.iter().any(|j| j == id))
    }

    fn item(&mut self, item: &Value, completed: bool) {
        let (Some(id), Some(fields)) = (text_of(item, "itemId"), item.as_object()) else {
            return;
        };
        let revision = item["revision"].as_u64().unwrap_or(0);
        if let Some(seen) = self.feed.items.get(id) {
            if revision <= seen.revision {
                return;
            }
        } else if self.feed.items.len() >= MAX_ITEMS {
            return;
        }
        let id = id.to_owned();
        let belongs = self.belongs(item) || self.compacting(item);
        let seen = self.feed.items.entry(id.clone()).or_insert_with(|| Seen {
            item: json!({}),
            revision,
            sent: 0,
            shown: false,
            prompted: false,
            reported: false,
        });
        seen.revision = revision;
        // A later revision may leave out what an earlier one said.
        if let Some(kept) = seen.item.as_object_mut() {
            for (key, value) in fields {
                if !value.is_null() {
                    kept.insert(key.clone(), value.clone());
                }
            }
        }
        let item = seen.item.clone();
        let kind = item["kind"].as_str().unwrap_or_default();
        // Subagents go on after their turn.
        if kind == "subagent" && self.subagents && text_of(&item, "childSessionId").is_some() {
            return self.subagent(&id, &item);
        }
        if !belongs && !seen.shown {
            return;
        }
        match kind {
            "userMessage" | "reminderChild" => {}
            "agentMessage" | "reasoning" => self.text(&id, &items::body(&item), kind, completed),
            _ => {
                let tool = item["tool"].as_str().unwrap_or_default();
                // The plan and the question are shown as themselves.
                if kind == "toolCall"
                    && ["write_todos", "request_user_input", "workflow"].contains(&tool)
                    && items::status(&item) != "failed"
                {
                    return;
                }
                self.tool(&id, items::tool_call(&item));
                if kind == "workflow" && self.subagents {
                    self.workflow(&id, &item);
                }
                if self.compacting(&item) && item["status"] != "inProgress" {
                    self.compacted(&item);
                }
            }
        }
    }

    /// Whether `item` is the compaction the prompt waits for.
    fn compacting(&self, item: &Value) -> bool {
        item["kind"] == "compaction" && self.turn.as_ref().is_some_and(|t| t.compact && t.sent)
    }

    fn compacted(&mut self, item: &Value) {
        if item["status"] == "cancelled" {
            self.finish_turn("cancelled");
        } else if items::status(item) == "completed" {
            self.finish_turn("end_turn");
        } else {
            let why = text_of(item, "failureReason")
                .or_else(|| text_of(item, "reason"))
                .unwrap_or("Muse could not compact the conversation");
            self.fail_turn(-32603, items::cut(why, 4096, false));
        }
    }

    /// Sends a tool call, or what changed of one already sent.
    fn tool(&mut self, id: &str, mut call: Value) {
        let Some(seen) = self.feed.items.get_mut(id) else {
            return;
        };
        let first = !std::mem::replace(&mut seen.shown, true);
        if first {
            self.end_retry("completed");
        }
        call["sessionUpdate"] = if first {
            "tool_call"
        } else {
            "tool_call_update"
        }
        .into();
        call["toolCallId"] = id.into();
        self.say(call);
    }

    /// Sends the part of a message or a thought that was not sent yet.
    fn text(&mut self, id: &str, text: &str, kind: &str, completed: bool) {
        let Some(seen) = self.feed.items.get(id) else {
            return;
        };
        if let Some(rest) = text.get(seen.sent..).filter(|rest| !rest.is_empty()) {
            let room = items::MAX_TEXT.saturating_sub(seen.sent);
            self.chunk(id, items::cut(rest, room, false), kind);
        }
        if completed && let Some(seen) = self.feed.items.get_mut(id) {
            seen.sent = items::MAX_TEXT;
        }
    }

    fn chunk(&mut self, id: &str, text: &str, kind: &str) {
        if text.is_empty() {
            return;
        }
        let Some(seen) = self.feed.items.get_mut(id) else {
            return;
        };
        let started = seen.sent > 0;
        seen.sent += text.len();
        seen.shown = true;
        self.end_retry("completed");
        let update = if kind == "reasoning" {
            "agent_thought_chunk"
        } else {
            "agent_message_chunk"
        };
        let mut text = text.to_owned();
        if !started && kind != "reasoning" {
            // Muse's messages are separate items; ACP's text is one stream.
            if self.feed.message.as_deref().is_some_and(|last| last != id) {
                text.insert_str(0, "\n\n");
            }
            self.feed.message = Some(id.to_owned());
        }
        self.say(json!({"sessionUpdate": update, "content": {"type": "text", "text": text}}));
    }

    fn delta(&mut self, params: &Value, now: Instant) {
        let (Some(id), Some(delta)) = (text_of(params, "itemId"), text_of(params, "delta")) else {
            return;
        };
        let field = params["field"].as_str().unwrap_or("text");
        let Some(seen) = self.feed.items.get_mut(id) else {
            return;
        };
        let kind = seen.item["kind"].as_str().unwrap_or_default().to_owned();
        match field {
            "output" | "visibleOutput" => {
                let mut output = seen.item["visibleOutput"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                output.push_str(items::cut(delta, items::MAX_TEXT, true));
                if output.len() > items::MAX_TEXT {
                    output = items::cut(&output, items::MAX_TEXT, true).to_owned();
                }
                seen.item["visibleOutput"] = output.into();
                if seen.shown {
                    if !self.feed.dirty.iter().any(|d| d == id) {
                        self.feed.dirty.push(id.to_owned());
                    }
                    self.feed.flush_at.get_or_insert(now + OUTPUT_PAUSE);
                }
            }
            _ if kind == "agentMessage" || kind == "reasoning" => {
                // A new part of a summary starts its own line.
                let part = seen.item["deltaField"].as_str();
                let next_part = seen.sent > 0 && part.is_some_and(|p| p != field);
                seen.item["deltaField"] = field.into();
                let belongs = seen.item.clone();
                if !self.belongs(&belongs) {
                    return;
                }
                let room = items::MAX_TEXT
                    .saturating_sub(self.feed.items.get(id).map_or(0, |seen| seen.sent));
                let text = if next_part {
                    format!("\n{}", items::cut(delta, room, false))
                } else {
                    items::cut(delta, room, false).to_owned()
                };
                self.chunk(id, &text, &kind);
            }
            _ => {}
        }
    }

    pub(super) fn flush_due(&mut self, now: Instant) {
        if self.feed.flush_at.is_some_and(|at| at <= now) {
            self.flush();
        }
    }

    fn flush(&mut self) {
        self.feed.flush_at = None;
        for id in std::mem::take(&mut self.feed.dirty) {
            let Some(item) = self.feed.items.get(&id).map(|seen| seen.item.clone()) else {
                return;
            };
            self.tool(&id, items::tool_call(&item));
        }
    }

    /// What is left of a turn is sent before its answer.
    pub(super) fn end_feed(&mut self, completed: bool) {
        self.flush();
        self.end_retry(if completed { "completed" } else { "failed" });
        self.feed.message = None;
        self.feed
            .items
            .retain(|_, seen| seen.item["kind"] == "subagent");
    }

    // ---- subagents -----------------------------------------------------------

    fn agent(&mut self, child: &str, title: &str, about: Option<&str>, stop: Option<&str>) {
        let state = match stop {
            Some(stop) => json!({"state": "idle", "stopReason": stop}),
            None => json!({"state": "running"}),
        };
        self.say(json!({
            "sessionUpdate": "subagent_update", "sessionId": child,
            "title": items::cut(title, 500, false),
            "description": about.map(|a| items::cut(a, 4096, false)),
            "state": state,
        }));
    }

    fn subagent(&mut self, id: &str, item: &Value) {
        let Some(child) = text_of(item, "childSessionId") else {
            return;
        };
        let Some(parent) = self.session.as_ref().map(|s| s.id.clone()) else {
            return;
        };
        let stop = match item["status"].as_str() {
            Some("inProgress") => (item["controlStatus"] == "resultReady").then_some("end_turn"),
            Some("completed") => Some("end_turn"),
            Some("cancelled") => Some("cancelled"),
            _ => Some("error"),
        };
        let title = text_of(item, "role").unwrap_or("Muse agent");
        let objective = text_of(item, "objective");
        self.agent(child, title, objective, stop);
        let result = item
            .pointer("/result/summary")
            .and_then(Value::as_str)
            .filter(|r| !r.is_empty())
            .or_else(|| text_of(item, "finalSummary"));
        let Some(seen) = self.feed.items.get_mut(id) else {
            return;
        };
        let prompt = objective.filter(|_| !std::mem::replace(&mut seen.prompted, true));
        let report = result.filter(|_| !std::mem::replace(&mut seen.reported, true));
        // Nothing reported yet: ask again on the next revision.
        seen.reported &= result.is_some();
        if let Some(prompt) = prompt {
            self.update(
                child,
                json!({
                    "sessionUpdate": "session_message",
                    "content": {"type": "text", "text": items::cut(prompt, items::MAX_TEXT, false)},
                    "senderSessionId": parent, "recipientSessionId": child,
                }),
            );
        }
        if let Some(report) = report {
            self.say(json!({
                "sessionUpdate": "session_message",
                "content": {"type": "text", "text": items::cut(report, items::MAX_TEXT, false)},
                "senderSessionId": child, "recipientSessionId": parent,
            }));
        }
    }

    /// The agents of a workflow, each as a subagent.
    fn workflow(&mut self, id: &str, item: &Value) {
        let ended = item["status"] != "inProgress";
        let children = item["children"].as_array().cloned().unwrap_or_default();
        for (index, child) in children.iter().take(64).enumerate() {
            let Some(child_id) = text_of(child, "childId") else {
                continue;
            };
            // Muse marks a failed attempt with `failureKind`, even when its
            // terminal is `completed`.
            let stop = match child["terminal"].as_str() {
                Some("completed") if child["failureKind"].is_null() => Some("end_turn"),
                Some("cancelled") => Some("cancelled"),
                Some(_) => Some("error"),
                None if ended => Some(match item["status"].as_str() {
                    Some("completed") => "end_turn",
                    Some("cancelled") => "cancelled",
                    _ => "error",
                }),
                None => None,
            };
            let fallback = format!("Agent {}", index + 1);
            let title = text_of(child, "label").unwrap_or(&fallback);
            let about = text_of(child, "failureReason").or_else(|| text_of(child, "phase"));
            self.agent(&format!("{id}:{child_id}"), title, about, stop);
        }
    }

    // ---- approvals and questions ---------------------------------------------

    fn ask(&mut self, ask: Ask, method: &str, mut params: Value) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        params["sessionId"] = session.id.clone().into();
        self.asked += 1;
        let id = format!("muse-{}", self.asked);
        self.out.push(Effect::Client(
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        ));
        self.asks.insert(id, ask);
    }

    /// Asks for a new approval, or again when Muse wants a further decision.
    fn approval(&mut self, params: &Value) {
        let Some(id) = text_of(params, "approvalId").map(str::to_owned) else {
            return;
        };
        let known = self.feed.approvals.get(&id);
        if known
            .is_some_and(|before| before["currentRequirementId"] == params["currentRequirementId"])
        {
            return;
        }
        let mut approval = known.cloned().unwrap_or_else(|| json!({}));
        if let (Some(kept), Some(new)) = (approval.as_object_mut(), params.as_object()) {
            kept.extend(new.clone());
        }
        let choices = items::approval_choices(&approval);
        let request = json!({
            "toolCall": items::approval_call(&approval),
            "options": items::approval_options(&choices),
        });
        let requirement = approval["currentRequirementId"].clone();
        self.feed.approvals.insert(id.clone(), approval);
        // The card of an earlier stage must not decide this one.
        self.close_asks(|ask| matches!(ask, Ask::Approval { id: open, .. } if *open == id));
        if !choices.is_empty() {
            let ask = Ask::Approval {
                id,
                requirement,
                choices,
            };
            self.ask(ask, "session/request_permission", request);
        }
    }

    fn question(&mut self, params: &Value, now: Instant) {
        let Some(id) = text_of(params, "userInputId") else {
            return;
        };
        if !self.feed.questions.insert(id.to_owned()) {
            return;
        }
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();
        let mut message = Vec::new();
        for question in params["questions"]
            .as_array()
            .into_iter()
            .flatten()
            .take(16)
        {
            let Some(key) = text_of(question, "id") else {
                continue;
            };
            let title = text_of(question, "header").unwrap_or_default();
            let asked = text_of(question, "question").unwrap_or_default();
            message.push(asked);
            let options: Vec<Value> = question["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|option| {
                    let label = text_of(option, "label")?;
                    Some(json!({"const": label, "title": label, "description": option["description"]}))
                })
                .take(64)
                .collect();
            let multiple = question.pointer("/selection/mode") == Some(&json!("multiple"));
            let mut field = json!({"type": "string", "title": title, "description": asked});
            if multiple && !options.is_empty() {
                field["type"] = "array".into();
                field["items"] = json!({"anyOf": options});
                // Muse wants an answer to every question, and the form demands
                // one only of a required field with a `minItems`. The note
                // marker makes "Other" part of this question, so words alone
                // count.
                let least = question["selection"]["minSelections"].as_u64();
                field["minItems"] = least.unwrap_or(0).max(1).into();
                if let Some(most) = question["selection"]["maxSelections"].as_u64() {
                    field["maxItems"] = most.into();
                }
                required.push(key.to_owned());
                properties.insert(key.to_owned(), field);
                properties.insert(
                    format!("{key}__other"),
                    json!({
                        "type": "string", "title": "Other",
                        "_meta": {"codex": {"questionId": key, "role": "user_note"}},
                    }),
                );
                continue;
            }
            if !options.is_empty() {
                field["oneOf"] = options.into();
            }
            required.push(key.to_owned());
            properties.insert(key.to_owned(), field);
        }
        if properties.is_empty() {
            let session = self.session.as_ref().map(|s| s.id.clone());
            let params = json!({
                "sessionId": session, "commandId": io::uuid_v7(), "userInputId": id,
            });
            self.call("userInput/cancel", params, Then::Answer, now);
            return;
        }
        let request = json!({
            "mode": "form",
            "message": items::cut(&message.join("\n"), 4096, false),
            "requestedSchema": {"type": "object", "properties": properties, "required": required},
            // A single choice takes typed words too.
            "_meta": {"cognition.ai/allowOther": true},
        });
        self.ask(Ask::Question(params.clone()), "elicitation/create", request);
    }

    /// Muse answered or dropped a question itself: it is taken back.
    fn settled(&mut self, params: &Value) {
        let Some(id) = text_of(params, "userInputId") else {
            return;
        };
        self.close_asks(|ask| matches!(ask, Ask::Question(input) if input["userInputId"] == id));
    }

    /// Takes back the requests `which` picks; answers to them are dropped.
    fn close_asks(&mut self, which: impl Fn(&Ask) -> bool) {
        let open: Vec<String> = self
            .asks
            .iter()
            .filter(|(_, ask)| which(ask))
            .map(|(request, _)| request.clone())
            .collect();
        for request in open {
            self.asks.remove(&request);
            self.withdraw(&request);
        }
    }

    fn withdraw(&mut self, request: &str) {
        self.out.push(Effect::Client(json!({
            "jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": request},
        })));
    }

    /// Takes back every open request; the host they came from is gone.
    pub(super) fn drop_asks(&mut self) {
        self.close_asks(|_| true);
        self.feed.approvals.clear();
        self.feed.questions.clear();
    }

    /// The client's answer to a request of ours.
    pub(super) fn answered(&mut self, id: &Value, result: &Value, now: Instant) {
        let Some(ask) = id.as_str().and_then(|id| self.asks.remove(id)) else {
            return;
        };
        let Some(session) = self.session.as_ref().map(|s| s.id.clone()) else {
            return;
        };
        if self.host.is_none() {
            return;
        }
        match ask {
            Ask::Approval {
                id: approval_id,
                requirement,
                choices,
            } => {
                let picked = result
                    .pointer("/outcome/optionId")
                    .and_then(Value::as_str)
                    .and_then(|picked| choices.iter().find(|c| c.1 == picked))
                    // No answer is never a yes.
                    .or_else(|| {
                        [Decision::Cancel, Decision::Decline]
                            .iter()
                            .find_map(|d| choices.iter().find(|c| c.0 == *d))
                    });
                let Some((_, choice, _)) = picked else {
                    return;
                };
                let params = json!({
                    "sessionId": session, "commandId": io::uuid_v7(), "approvalId": approval_id,
                    "requirementId": requirement, "choiceId": choice,
                });
                self.call("approval/decide", params, Then::Answer, now);
            }
            Ask::Question(input) => {
                let mut params = json!({
                    "sessionId": session, "commandId": io::uuid_v7(),
                    "userInputId": input["userInputId"],
                });
                // Muse refuses answers that leave a question out.
                let asked = input["questions"].as_array().map_or(0, Vec::len);
                let answers = (result["action"] == "accept")
                    .then(|| answers(&input, &result["content"]))
                    .filter(|answers| answers.len() == asked);
                match answers {
                    Some(answers) => {
                        params["answers"] = answers.into();
                        self.call("userInput/answer", params, Then::Answer, now);
                    }
                    None => {
                        self.call("userInput/cancel", params, Then::Answer, now);
                    }
                }
            }
        }
    }
}

/// An accepted form as Muse's answers.
fn answers(input: &Value, content: &Value) -> Vec<Value> {
    let typed = |text: &str| items::cut(text.trim(), MAX_FREE_TEXT, false).to_owned();
    input["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|question| {
            let id = text_of(question, "id")?;
            let is_option = |label: &str| {
                question["options"]
                    .as_array()
                    .is_some_and(|all| all.iter().any(|o| o["label"] == label))
            };
            let other = text_of(content, &format!("{id}__other"))
                .map(typed)
                .filter(|t| !t.is_empty());
            let mut answer = json!({"questionId": id});
            match &content[id] {
                Value::Array(picked) if !picked.is_empty() => {
                    answer["selectedLabels"] = picked.clone().into();
                    if let Some(other) = other {
                        answer["note"] = other.into();
                    }
                }
                Value::String(text) if is_option(text) => {
                    answer["selectedLabel"] = text.clone().into();
                }
                Value::String(text) if !text.trim().is_empty() => {
                    answer["freeText"] = typed(text).into();
                }
                _ => answer["freeText"] = other?.into(),
            }
            Some(answer)
        })
        .collect()
}
