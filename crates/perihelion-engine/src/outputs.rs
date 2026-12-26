//! `send_to_user` and `submit_output`, after T3 Code's: words the user must
//! read as written, and a turn's result as data when the message asked for it.

use perihelion_core::ThreadId;
use serde_json::{Value, json};

use crate::agent_tools::{AgentAnswer, AgentEffect};
use crate::engine::Engine;

/// The longest message and result, as T3 Code's.
const MAX_MESSAGE: usize = 4_000;
const MAX_OUTPUT: usize = 200_000;
/// What [`mismatch`] checks, and words that only describe.
const KEYWORDS: [&str; 12] = [
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "const",
    "title",
    "description",
    "default",
    "examples",
    "$schema",
];

fn schema_key(chat: &ThreadId) -> String {
    format!("output_schema:{chat}")
}

fn output_key(chat: &ThreadId) -> String {
    format!("output:{chat}")
}

/// Why Perihelion cannot hold a result to `schema`.
fn unchecked(schema: &Value) -> Option<String> {
    let Some(object) = schema.as_object() else {
        return Some("A schema is a JSON object.".into());
    };
    if let Some(word) = object.keys().find(|key| !KEYWORDS.contains(&key.as_str())) {
        return Some(format!(
            "Perihelion can't check `{word}`; use type, properties, required, \
             additionalProperties, items, enum and const."
        ));
    }
    let properties = object.get("properties").and_then(Value::as_object);
    properties
        .into_iter()
        .flat_map(|fields| fields.values())
        .chain(object.get("items"))
        .chain(
            object
                .get("additionalProperties")
                .filter(|more| !more.is_boolean()),
        )
        .find_map(unchecked)
}

/// Where `value` does not fit `schema`, or `None` when it does.
fn mismatch(value: &Value, schema: &Value, at: &str) -> Option<String> {
    let is = |name: &str| match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    };
    let fits = match &schema["type"] {
        Value::String(name) => is(name),
        Value::Array(names) => names.iter().filter_map(Value::as_str).any(is),
        _ => true,
    };
    if !fits {
        return Some(format!("{at} is not of type {}.", schema["type"]));
    }
    if schema["enum"]
        .as_array()
        .is_some_and(|allowed| !allowed.contains(value))
        || schema.get("const").is_some_and(|only| only != value)
    {
        return Some(format!("{at} is not one of the allowed values."));
    }
    if let Some(object) = value.as_object() {
        let required = schema["required"].as_array();
        if let Some(missing) = required
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|name| !object.contains_key(*name))
        {
            return Some(format!("{at}.{missing} is missing."));
        }
        for (name, field) in object {
            let inner = format!("{at}.{name}");
            let own = &schema["properties"][name];
            let found = if !own.is_null() {
                mismatch(field, own, &inner)
            } else {
                match &schema["additionalProperties"] {
                    Value::Bool(false) => Some(format!("{inner} is not allowed.")),
                    Value::Object(_) => mismatch(field, &schema["additionalProperties"], &inner),
                    _ => None,
                }
            };
            if found.is_some() {
                return found;
            }
        }
    }
    let items = &schema["items"];
    value
        .as_array()
        .filter(|_| !items.is_null())?
        .iter()
        .enumerate()
        .find_map(|(index, item)| mismatch(item, items, &format!("{at}[{index}]")))
}

impl Engine {
    /// Remembers what the next turn of `chat` has to return, or that it has to
    /// return nothing, and returns the words that ask for it.
    pub(crate) fn expect_output(&self, chat: &ThreadId, schema: &Value) -> Result<String, String> {
        let error = |e: perihelion_store::StoreError| e.to_string();
        self.store()
            .delete_setting(&output_key(chat))
            .map_err(error)?;
        if schema.is_null() {
            self.store()
                .delete_setting(&schema_key(chat))
                .map_err(error)?;
            return Ok(String::new());
        }
        if let Some(reason) = unchecked(schema) {
            return Err(reason);
        }
        let schema = schema.to_string();
        self.store()
            .set_setting(&schema_key(chat), &schema)
            .map_err(error)?;
        Ok(format!(
            "\n\nReturn your result with submit_output, as JSON that fits this schema:\n{schema}"
        ))
    }

    /// What the latest turn of `chat` returned as data.
    pub(crate) fn output_of(&self, chat: &ThreadId) -> Option<String> {
        let saved = self.store().get_setting(&output_key(chat)).ok()??;
        let (run, output) = saved.split_once(' ')?;
        let latest = self.store().latest_run(chat).ok()??;
        (latest.id.to_string() == run).then(|| output.to_owned())
    }

    pub(crate) fn output_tool(
        &self,
        caller: &ThreadId,
        tool: &str,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        let error = |e: perihelion_store::StoreError| e.to_string();
        if tool == "send_to_user" {
            let message = args["message"].as_str().unwrap_or("");
            if message.trim().is_empty() || message.chars().count() > MAX_MESSAGE {
                return Err(format!(
                    "message is required, at most {MAX_MESSAGE} characters."
                ));
            }
            self.store()
                .insert_agent_message(caller, message)
                .map_err(error)?
                .ok_or("This turn has ended, so Perihelion did nothing.")?;
            return Ok(AgentAnswer::said(json!({
                "sentMessage": message,
                "message": "Shown to the user. Don't repeat it.",
            })));
        }
        let schema = self
            .store()
            .get_setting(&schema_key(caller))
            .map_err(error)?
            .and_then(|schema| serde_json::from_str::<Value>(&schema).ok())
            .ok_or("This turn's message asked for no data.")?;
        let text = args["json"].as_str().unwrap_or("");
        if text.len() > MAX_OUTPUT {
            return Err(format!("json is at most {MAX_OUTPUT} characters."));
        }
        let value: Value =
            serde_json::from_str(text).map_err(|e| format!("json is not JSON: {e}"))?;
        if let Some(found) = mismatch(&value, &schema, "$") {
            return Err(found);
        }
        let run = self
            .store()
            .latest_run(caller)
            .map_err(error)?
            .ok_or("This chat has no turn.")?;
        self.store()
            .set_setting(&output_key(caller), &format!("{} {value}", run.id))
            .map_err(error)?;
        Ok(AgentAnswer::with(
            json!({"runId": run.id.to_string()}),
            Vec::<AgentEffect>::new(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_is_held_to_its_schema() {
        let schema = json!({
            "type": "object",
            "required": ["ok"],
            "additionalProperties": false,
            "properties": {
                "ok": {"type": "boolean"},
                "files": {"type": "array", "items": {"type": "string"}},
            },
        });
        assert_eq!(unchecked(&schema), None);
        assert_eq!(
            mismatch(&json!({"ok": true, "files": ["a"]}), &schema, "$"),
            None
        );
        for wrong in [
            json!({}),
            json!({"ok": 1}),
            json!({"ok": true, "files": [1]}),
            json!({"ok": true, "more": 1}),
        ] {
            assert!(mismatch(&wrong, &schema, "$").is_some(), "{wrong}");
        }
        assert!(unchecked(&json!({"type": "string", "pattern": "a"})).is_some());
    }
}
