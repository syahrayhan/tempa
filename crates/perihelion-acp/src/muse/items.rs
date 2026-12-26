//! What Muse Code reports, as ACP shows it: tool calls, approval choices, models
//! and usage limits. Ported from T3 Code's `provider-muse` (MIT).

use std::collections::HashSet;

use serde_json::{Value, json};

/// Most bytes of one message, one output or one argument list kept from Muse.
pub(super) const MAX_TEXT: usize = 1024 * 1024;
/// Most bytes of a tool call's output sent on.
const MAX_OUTPUT: usize = 64 * 1024;
const MAX_TITLE: usize = 500;

/// The string at `key`, empty text counting as none.
pub(super) fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str().filter(|text| !text.is_empty())
}

/// At most `max` bytes of `text`, its end where `tail` is asked for.
pub(super) fn cut(text: &str, max: usize, tail: bool) -> &str {
    if text.len() <= max {
        return text;
    }
    if tail {
        let mut at = text.len() - max;
        while !text.is_char_boundary(at) {
            at += 1;
        }
        &text[at..]
    } else {
        let mut at = max;
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        &text[..at]
    }
}

fn title(text: &str) -> String {
    cut(text.lines().next().unwrap_or_default(), MAX_TITLE, false).to_owned()
}

/// A summary's parts, or the text itself.
pub(super) fn body(item: &Value) -> String {
    if let Some(text) = text_of(item, "text") {
        return text.to_owned();
    }
    let summary: Vec<&str> = item
        .get("summary")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    match summary.is_empty() {
        true => text_of(item, "fallbackText").unwrap_or_default().to_owned(),
        false => summary.join("\n"),
    }
}

/// How an item stands, in ACP's words.
pub(super) fn status(item: &Value) -> &'static str {
    let compaction_failed = item["kind"] == "compaction"
        && text_of(item, "outcome").is_some_and(|outcome| outcome != "compacted");
    match item["status"].as_str() {
        Some("inProgress") => "in_progress",
        Some("completed") if !compaction_failed => "completed",
        _ => "failed",
    }
}

fn is_command(item: &Value) -> bool {
    let tool = text_of(item, "tool").unwrap_or_default().to_lowercase();
    item["kind"] == "userShell"
        || ["shell", "bash", "exec_command"]
            .iter()
            .any(|word| tool.contains(word))
}

/// The arguments the model wrote; while they stream they may not parse yet.
fn args(item: &Value) -> Value {
    text_of(item, "args")
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

fn first<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| args.get(*key)?.as_str())
}

/// The `tool_call` fields of an item: title, kind, input, places, content and status.
pub(super) fn tool_call(item: &Value) -> Value {
    let args = args(item);
    let tool = text_of(item, "tool").or_else(|| text_of(item, "kind"));
    let tool = tool.unwrap_or("tool");
    let lower = tool.to_lowercase();
    let failure = (status(item) == "failed").then(|| {
        text_of(item, "failureReason").map_or_else(
            || {
                format!(
                    "Muse reported {}.",
                    item["status"].as_str().unwrap_or("a failure")
                )
            },
            str::to_owned,
        )
    });
    let output = [
        item["visibleOutput"].as_str(),
        item.pointer("/result/summary").and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    .map(str::to_owned)
    .next()
    .unwrap_or_else(|| {
        let mut said = body(item);
        if said.is_empty() {
            said = text_of(item, "finalSummary")
                .or_else(|| text_of(item, "objective"))
                .unwrap_or_default()
                .to_owned();
        }
        said
    });
    let output = match &failure {
        Some(why) if output.is_empty() => why.clone(),
        Some(why) => format!("{why}\n{output}"),
        None => output,
    };
    let text = |text: &str| {
        if text.is_empty() {
            json!([])
        } else {
            json!([{"type": "content", "content": {"type": "text", "text": cut(text, MAX_OUTPUT, true)}}])
        }
    };
    let mut content = text(&output);
    let mut locations = json!([]);
    let file = first(&args, &["file_path", "path", "filePath"])
        .map(str::trim)
        .filter(|path| !path.is_empty());
    let (name, kind, input) = if is_command(item) {
        let command = text_of(item, "commandText")
            .or_else(|| first(&args, &["command", "cmd"]))
            .or_else(|| text_of(item, "args"))
            .unwrap_or_default();
        let command = cut(command, MAX_OUTPUT, false);
        (title(command), "execute", json!({"command": command}))
    } else if item["kind"] == "toolCall"
        && ["write", "edit", "patch"].iter().any(|w| lower.contains(w))
        && let Some(path) = file
    {
        locations = json!([{"path": path}]);
        let new = first(
            &args,
            &["new_string", "new_str", "newStr", "newText", "content"],
        );
        match new {
            Some(new) if failure.is_none() => {
                let old = first(&args, &["old_string", "old_str", "oldStr", "oldText"]);
                content = json!([{
                    "type": "diff", "path": path,
                    "oldText": old.map(|old| cut(old, MAX_TEXT, false)),
                    "newText": cut(new, MAX_TEXT, false),
                }]);
            }
            _ => {
                if let Some(diff) = first(&args, &["diff", "patch", "diffStr"]) {
                    content = text(diff);
                }
            }
        }
        (
            title(&format!("{tool} {path}")),
            "edit",
            json!({"path": path}),
        )
    } else if item["kind"] == "toolCall"
        && ["web", "browse", "fetch"].iter().any(|w| lower.contains(w))
    {
        let query = first(&args, &["query", "url", "pattern"]).unwrap_or(tool);
        (title(query), "fetch", args.clone())
    } else {
        let name = match item["kind"].as_str() {
            Some("subagent") => text_of(item, "objective")
                .or_else(|| text_of(item, "role"))
                .unwrap_or("Muse agent"),
            Some("workflow") => text_of(item, "entryId").unwrap_or("Workflow"),
            Some("compaction") => "Context compacted",
            _ => tool,
        };
        let kind = if ["grep", "glob", "search"].iter().any(|w| lower.contains(w)) {
            "search"
        } else if lower.contains("read") {
            "read"
        } else {
            "other"
        };
        if let Some(path) = file {
            locations = json!([{"path": path}]);
        }
        (title(name), kind, args.clone())
    };
    let name = match &failure {
        Some(why) => title(&format!("{name}: {why}")),
        None => name,
    };
    json!({
        "title": name, "kind": kind, "rawInput": input, "locations": locations,
        "content": content, "status": status(item),
    })
}

// ---- approvals ---------------------------------------------------------------

/// What one of Muse's choices means here; the order is the order shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Decision {
    Accept,
    AcceptForSession,
    AcceptAlways,
    Decline,
    Cancel,
}

impl Decision {
    fn of(choice: &Value) -> Option<Self> {
        match choice["decision"].as_str()? {
            "approved" => Some(Self::Accept),
            "approvedForSession" => Some(Self::AcceptForSession),
            "approvedPolicyAmendment" => match choice["scope"].as_str()? {
                "session" => Some(Self::AcceptForSession),
                "localPersistent" => Some(Self::AcceptAlways),
                _ => None,
            },
            "denied" | "deniedPolicyAmendment" => Some(Self::Decline),
            "abort" => Some(Self::Cancel),
            _ => None,
        }
    }

    fn acp_kind(self) -> &'static str {
        match self {
            Self::Accept => "allow_once",
            Self::AcceptForSession | Self::AcceptAlways => "allow_always",
            Self::Decline | Self::Cancel => "reject_once",
        }
    }
}

/// The choices offered: what each means, its id in Muse and its label.
pub(super) type Choices = Vec<(Decision, String, String)>;

/// One choice per decision, the narrowest one. Shell approvals offer abort
/// instead of denied, so decline falls back to it.
pub(super) fn approval_choices(approval: &Value) -> Choices {
    let rank = |choice: &Value| {
        let scope = match choice["scope"].as_str() {
            Some("once") => 0,
            Some("session") => 2,
            _ => 4,
        };
        let amends = choice["decision"]
            .as_str()
            .is_some_and(|d| d.ends_with("PolicyAmendment"));
        scope + u8::from(amends)
    };
    let mut best: std::collections::BTreeMap<Decision, &Value> = Default::default();
    for choice in approval["availableChoices"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(decision) = Decision::of(choice) else {
            continue;
        };
        if text_of(choice, "choiceId").is_none() {
            continue;
        }
        if best
            .get(&decision)
            .is_none_or(|previous| rank(choice) < rank(previous))
        {
            best.insert(decision, choice);
        }
    }
    if !best.contains_key(&Decision::Decline)
        && let Some(abort) = best.get(&Decision::Cancel).copied()
    {
        best.insert(Decision::Decline, abort);
    }
    best.into_iter()
        .map(|(decision, choice)| {
            let id = choice["choiceId"].as_str().unwrap_or_default().to_owned();
            let label = title(choice["label"].as_str().unwrap_or_default());
            (decision, id, label)
        })
        .collect()
}

/// The `options` of the permission request; an abort that only stands in for
/// decline is listed once.
pub(super) fn approval_options(choices: &[(Decision, String, String)]) -> Vec<Value> {
    let decline = choices.iter().find(|c| c.0 == Decision::Decline);
    choices
        .iter()
        .filter(|(decision, id, _)| {
            *decision != Decision::Cancel || decline.is_none_or(|d| d.1 != *id)
        })
        .map(|(decision, id, label)| json!({"optionId": id, "name": label, "kind": decision.acp_kind()}))
        .collect()
}

/// The `toolCall` of a permission request.
pub(super) fn approval_call(approval: &Value) -> Value {
    let subject = &approval["subject"];
    let kind = match (subject["kind"].as_str(), subject["access"].as_str()) {
        (Some("shell"), _) => "execute",
        (Some("fileAccess"), Some("read")) => "read",
        (Some("fileAccess"), _) => "edit",
        _ => "other",
    };
    let asked = text_of(subject, "command")
        .or_else(|| text_of(subject, "path"))
        .or_else(|| text_of(subject, "host"))
        .or_else(|| text_of(subject, "target"))
        .or_else(|| text_of(approval, "toolName"))
        .unwrap_or("Muse requests permission");
    let mut input = serde_json::Map::new();
    for key in ["command", "path", "host", "target"] {
        if let Some(value) = text_of(subject, key) {
            input.insert(key.to_owned(), value.into());
        }
    }
    let locations = text_of(subject, "path").map_or_else(|| json!([]), |p| json!([{"path": p}]));
    let id = text_of(approval, "itemId").or_else(|| text_of(approval, "approvalId"));
    json!({
        "toolCallId": id, "title": title(asked), "kind": kind, "status": "pending",
        "rawInput": input, "locations": locations,
    })
}

// ---- models ------------------------------------------------------------------

const EFFORTS: [(&str, &str); 8] = [
    ("none", "None"),
    ("minimal", "Minimal"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra High"),
    ("max", "Max"),
    ("ultra", "Ultra"),
];
const FALLBACK_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Model {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub efforts: Vec<&'static str>,
    pub default_effort: Option<&'static str>,
}

impl Model {
    /// The effort to send: the one picked where the model takes it, else its own.
    pub fn effort(&self, picked: Option<&str>) -> Option<&'static str> {
        picked
            .and_then(|picked| self.efforts.iter().find(|e| **e == picked).copied())
            .or(self.default_effort)
    }

    /// The reasoning config option, when the model has one.
    pub fn options(&self, picked: Option<&str>) -> Value {
        let Some(current) = self.effort(picked) else {
            return json!([]);
        };
        let choices: Vec<Value> = self
            .efforts
            .iter()
            .filter_map(|id| EFFORTS.iter().find(|e| e.0 == *id))
            .map(|(value, name)| json!({"value": value, "name": name}))
            .collect();
        json!([{
            "id": "reasoning_effort", "name": "Reasoning", "category": "thought_level",
            "type": "select", "currentValue": current, "options": choices,
        }])
    }
}

/// A model the catalog does not list.
pub(super) fn unlisted(id: &str) -> Model {
    Model {
        id: id.to_owned(),
        name: id.to_owned(),
        is_default: false,
        efforts: FALLBACK_EFFORTS.to_vec(),
        default_effort: Some("high"),
    }
}

fn effort_named(id: &str) -> Option<&'static str> {
    EFFORTS.iter().find(|e| e.0 == id).map(|e| e.0)
}

/// `model/list`, Meta's models only, each once.
pub(super) fn catalog(result: &Value) -> Vec<Model> {
    if result["providerId"] != "meta" {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    result["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| model["providerId"] == "meta")
        .filter_map(|model| {
            let id = text_of(model, "modelId").filter(|id| id.len() <= 256)?;
            if !seen.insert(id) {
                return None;
            }
            let label = title(model["displayLabel"].as_str().unwrap_or_default().trim());
            let name = match label.as_str() {
                "" => id.to_owned(),
                same if same == id && id.starts_with("muse-") => id
                    .split('-')
                    .map(|word| {
                        let mut chars = word.chars();
                        chars.next().map_or_else(String::new, |c| {
                            c.to_ascii_uppercase().to_string() + chars.as_str()
                        })
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => label.clone(),
            };
            let reported = model.get("variants").and_then(Value::as_array);
            let efforts: Vec<&'static str> = match reported {
                Some(list) => list
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(effort_named)
                    .collect(),
                None => FALLBACK_EFFORTS.to_vec(),
            };
            let preferred = match reported {
                Some(_) => model["defaultReasoningEffort"].as_str(),
                None => Some("high"),
            };
            let default_effort = preferred
                .and_then(|p| efforts.iter().find(|e| **e == p))
                .or_else(|| efforts.first())
                .copied();
            Some(Model {
                id: id.to_owned(),
                name,
                is_default: model["isDefault"] == true,
                efforts,
                default_effort,
            })
        })
        .collect()
}

// ---- failures ----------------------------------------------------------------

/// Milliseconds of `2026-01-02T03:04:05[.6]Z` or `…+01:00`.
fn iso_ms(text: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    let mut rest = text.get(19..)?;
    if let Some(fraction) = rest.strip_prefix('.') {
        rest = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let offset = match rest.chars().next()? {
        'Z' | 'z' => 0,
        sign @ ('+' | '-') => {
            let hours = rest.get(1..3)?.parse::<i64>().ok()?;
            let minutes = rest.get(4..6)?.parse::<i64>().ok()?;
            (hours * 60 + minutes) * if sign == '+' { 1 } else { -1 }
        }
        _ => return None,
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since 1970-01-01, with the year starting in March.
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    Some(((days * 24 + hour) * 60 + minute - offset) * 60_000 + second * 1000)
}

/// Meta may refuse through a proxy that leaves the quota out, so the words count too.
pub(super) fn is_usage_limit(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w == "429")
        && (lower.contains("quota") || lower.contains("usage limit"))
}

/// When every exhausted window is open again: the latest reset still ahead,
/// among those of the last usage report, the refusal's quota and its words.
pub(super) fn limit_resets_at(
    usage: Option<&Value>,
    quota_ms: Option<f64>,
    message: &str,
    now_ms: i64,
) -> Option<i64> {
    let windows = ["window", "weekly"].map(|name| {
        let window = &usage?[name];
        (window["usedPercent"].as_f64()? >= 100.0).then_some(window["resetsAtMs"].as_f64()?)
    });
    let lower = message.to_ascii_lowercase();
    let named = lower
        .find("resets at ")
        .and_then(|at| iso_ms(message.get(at + "resets at ".len()..)?));
    windows
        .into_iter()
        .chain([quota_ms])
        .flatten()
        .filter(|ms| ms.is_finite() && *ms <= 8.64e15)
        .map(|ms| ms as i64)
        .chain(named)
        .filter(|ms| *ms > now_ms)
        .max()
}

/// Whether a failure says that nobody is signed in.
pub(super) fn is_signed_out(kind: &str, message: &str) -> bool {
    let lower = message.to_lowercase();
    kind == "authRequired"
        || [
            "not logged in",
            "not signed in",
            "unauthorized",
            "unauthenticated",
            "muse login",
            "authentication required",
            "http 401",
            "status 401",
        ]
        .iter()
        .any(|sign| lower.contains(sign))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(id: &str, decision: &str, scope: &str) -> Value {
        json!({"choiceId": id, "label": id, "decision": decision, "scope": scope})
    }

    #[test]
    fn denied_and_abort_stay_apart_when_both_are_offered() {
        let choices = approval_choices(&json!({"availableChoices": [
            choice("deny", "denied", "once"), choice("abort", "abort", "once"),
        ]}));
        assert_eq!(
            choices.iter().map(|c| (c.0, &*c.1)).collect::<Vec<_>>(),
            [(Decision::Decline, "deny"), (Decision::Cancel, "abort")]
        );
        assert_eq!(approval_options(&choices).len(), 2);
    }

    #[test]
    fn narrowest_choice_wins_and_abort_stands_in_for_decline() {
        let choices = approval_choices(&json!({"availableChoices": [
            choice("always", "approvedPolicyAmendment", "localPersistent"),
            choice("amend", "approvedPolicyAmendment", "session"),
            choice("session", "approvedForSession", "session"),
            choice("odd", "approvedPolicyAmendment", "everywhere"),
            choice("once", "approved", "once"),
            choice("abort", "abort", "once"),
        ]}));
        let options = approval_options(&choices);
        let ids: Vec<_> = options.iter().map(|o| o["optionId"].clone()).collect();
        assert_eq!(ids, ["once", "session", "always", "abort"]);
        assert_eq!(options[3]["kind"], "reject_once");
    }

    #[test]
    fn a_catalog_keeps_metas_models_and_their_efforts() {
        let models = catalog(&json!({"providerId": "meta", "models": [
            {"modelId": "muse-spark-1", "displayLabel": "muse-spark-1", "providerId": "meta", "isDefault": true},
            {"modelId": "muse-spark-1", "displayLabel": "again", "providerId": "meta"},
            {"modelId": "other", "displayLabel": "Other", "providerId": "else"},
            {"modelId": "plain", "displayLabel": "Plain", "providerId": "meta", "variants": []},
            {"modelId": "low", "displayLabel": "", "providerId": "meta",
             "variants": ["low", "huge", "medium"], "defaultReasoningEffort": "medium"},
        ]}));
        assert_eq!(
            models.iter().map(|m| &*m.name).collect::<Vec<_>>(),
            ["Muse Spark 1", "Plain", "low"]
        );
        assert_eq!(models[0].effort(None), Some("high"));
        assert_eq!(models[0].effort(Some("max")), Some("max"));
        assert_eq!(models[1].effort(Some("max")), None);
        assert_eq!(models[1].options(None), json!([]));
        assert_eq!(models[2].efforts, ["low", "medium"]);
        assert_eq!(models[2].effort(Some("max")), Some("medium"));
        assert!(catalog(&json!({"providerId": "else", "models": []})).is_empty());
    }

    #[test]
    fn the_latest_future_reset_counts() {
        let usage = json!({
            "window": {"usedPercent": 100, "resetsAtMs": 5_000},
            "weekly": {"usedPercent": 40, "resetsAtMs": 90_000},
        });
        assert_eq!(
            limit_resets_at(Some(&usage), Some(2_000.0), "", 1_000),
            Some(5_000)
        );
        assert_eq!(limit_resets_at(Some(&usage), None, "", 10_000), None);
        assert_eq!(
            limit_resets_at(
                None,
                None,
                "429 usage limit; resets at 1970-01-01T01:00:01+01:00",
                0
            ),
            Some(1000)
        );
        assert_eq!(iso_ms("2026-12-26T00:00:00.5Z"), Some(1_798_243_200_000),);
        assert!(is_usage_limit("HTTP 429: usage limit"));
        assert!(!is_usage_limit("HTTP 4290 quota"));
    }

    #[test]
    fn items_read_as_tool_calls() {
        let run = tool_call(&json!({
            "kind": "toolCall", "tool": "bash", "status": "completed",
            "args": "{\"command\":\"ls -a\"}", "visibleOutput": "a",
        }));
        assert_eq!(run["kind"], "execute");
        assert_eq!(run["rawInput"]["command"], "ls -a");
        assert_eq!(run["content"][0]["content"]["text"], "a");
        let edit = tool_call(&json!({
            "kind": "toolCall", "tool": "edit_file", "status": "completed",
            "args": "{\"file_path\":\"a.rs\",\"old_string\":\"a\",\"new_string\":\"b\"}",
        }));
        assert_eq!(edit["kind"], "edit");
        assert_eq!(edit["content"][0]["newText"], "b");
        let failed = tool_call(&json!({
            "kind": "toolCall", "tool": "read_file", "status": "failed",
            "failureReason": "no such file",
        }));
        assert_eq!(failed["title"], "read_file: no such file");
        assert_eq!(failed["kind"], "read");
        assert_eq!(failed["status"], "failed");
    }
}
