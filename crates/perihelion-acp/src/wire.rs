//! Lenient parsing of agent messages into [`AgentEvent`]s.
//!
//! Field names follow the ACP schema (`agent-client-protocol-schema` v1). All
//! structs ignore unknown fields, and unknown or malformed `session/update`
//! kinds produce no events instead of errors.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;

use crate::event::{
    AgentCommand, AgentEvent, AuthMethod, ConfigOption, ConfigSelectOption, ModeOption,
    ModelOption, PermissionKind, PermissionOption, PlanEntry, PlanStatus, SessionConfig,
    SubagentState, TerminalAuth, ToolDiff, ToolKind, ToolStatus, UsageCost,
};
use crate::fsops::names_protected;

/// Protocol version this client speaks.
pub(crate) const PROTOCOL_VERSION: u32 = 1;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateParams {
    session_id: String,
    update: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolCallWire {
    tool_call_id: String,
    #[serde(default)]
    title: String,
    #[serde(default = "default_kind")]
    kind: ToolKind,
    #[serde(default = "default_status")]
    status: ToolStatus,
    #[serde(default)]
    raw_input: Value,
    #[serde(default)]
    locations: Vec<Value>,
    #[serde(default)]
    content: Vec<Value>,
}

fn default_kind() -> ToolKind {
    ToolKind::Other
}

fn default_status() -> ToolStatus {
    ToolStatus::Pending
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolCallUpdateWire {
    tool_call_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    status: Option<ToolStatus>,
    #[serde(default)]
    content: Option<Vec<Value>>,
}

#[derive(Deserialize)]
struct PlanWire {
    #[serde(default)]
    entries: Vec<PlanEntryWire>,
}

#[derive(Deserialize)]
struct PlanEntryWire {
    #[serde(default)]
    content: String,
    #[serde(default = "default_plan_status")]
    status: PlanStatus,
}

fn default_plan_status() -> PlanStatus {
    PlanStatus::Pending
}

#[derive(Deserialize)]
struct UsageWire {
    used: u64,
    size: u64,
    #[serde(default)]
    cost: Option<CostWire>,
}

#[derive(Deserialize)]
struct CostWire {
    amount: f64,
    currency: String,
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn model_options(models: &Value) -> Vec<ModelOption> {
    let list = models.get("availableModels").and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .filter_map(|m| {
            let id = str_field(m, "modelId").or_else(|| str_field(m, "id"))?;
            Some(ModelOption {
                name: str_field(m, "name").unwrap_or_else(|| id.clone()),
                description: str_field(m, "description"),
                id,
            })
        })
        .collect()
}

fn mode_options(modes: &Value) -> Vec<ModeOption> {
    let list = modes.get("availableModes").and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .filter_map(|m| {
            let id = str_field(m, "id")?;
            Some(ModeOption {
                name: str_field(m, "name").unwrap_or_else(|| id.clone()),
                description: str_field(m, "description"),
                id,
            })
        })
        .collect()
}

fn select_option(v: &Value, group: Option<&str>) -> Option<ConfigSelectOption> {
    let value = str_field(v, "value")?;
    Some(ConfigSelectOption {
        name: str_field(v, "name").unwrap_or_else(|| value.clone()),
        description: str_field(v, "description"),
        group: group.map(str::to_owned),
        value,
    })
}

/// Parse a `configOptions` array. Non-select options and malformed entries
/// are skipped. Select choices are either flat `{value, name}` or grouped
/// `{group, name?, options: [...]}`; groups are flattened and each choice
/// keeps its group label (`name`, falling back to the group id).
pub(crate) fn parse_config_options(value: &Value) -> Vec<ConfigOption> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| {
            if o.get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t != "select")
            {
                return None;
            }
            let id = str_field(o, "id")?;
            let mut options = Vec::new();
            for item in o
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                match item.get("options").and_then(Value::as_array) {
                    Some(inner) => {
                        let label = str_field(item, "name").or_else(|| str_field(item, "group"));
                        options.extend(
                            inner
                                .iter()
                                .filter_map(|i| select_option(i, label.as_deref())),
                        );
                    }
                    None => options.extend(select_option(item, None)),
                }
            }
            Some(ConfigOption {
                name: str_field(o, "name").unwrap_or_else(|| id.clone()),
                category: str_field(o, "category"),
                current_value: str_field(o, "currentValue").unwrap_or_default(),
                options,
                id,
            })
        })
        .collect()
}

/// The config option that holds the permission mode of an agent that offers it
/// only that way.
pub(crate) fn mode_option(options: &[ConfigOption]) -> Option<&ConfigOption> {
    let named = |o: &&ConfigOption| o.category.is_none() && o.id == "mode";
    options
        .iter()
        .find(|o| o.category.as_deref() == Some("mode"))
        .or_else(|| options.iter().find(named))
}

/// Parse the `models`, `modes` and `configOptions` of a `session/new` or
/// `session/load` result. Modes offered only as a config option are read from
/// it.
pub(crate) fn parse_session_config(result: &Value) -> SessionConfig {
    let models = result.get("models").unwrap_or(&Value::Null);
    let modes = result.get("modes").unwrap_or(&Value::Null);
    let mut config = SessionConfig {
        current_model_id: str_field(models, "currentModelId"),
        available_models: model_options(models),
        current_mode_id: str_field(modes, "currentModeId"),
        available_modes: mode_options(modes),
        config_options: result
            .get("configOptions")
            .map(parse_config_options)
            .unwrap_or_default(),
    };
    config.adopt_mode_option();
    config
}

impl SessionConfig {
    /// Reads the modes from the config options when none are known yet. True
    /// when that found some.
    pub fn adopt_mode_option(&mut self) -> bool {
        if !self.available_modes.is_empty() {
            return false;
        }
        let Some(option) = mode_option(&self.config_options) else {
            return false;
        };
        self.current_mode_id = Some(option.current_value.clone());
        self.available_modes = option
            .options
            .iter()
            .map(|choice| ModeOption {
                id: choice.value.clone(),
                name: choice.name.clone(),
                description: choice.description.clone(),
            })
            .collect();
        !self.available_modes.is_empty()
    }
}

/// Text of a content block, `None` for non-text blocks.
fn block_text(block: &Value) -> Option<String> {
    if block.get("type")?.as_str()? != "text" {
        return None;
    }
    Some(block.get("text")?.as_str()?.to_owned())
}

/// Collect the text and the first diff out of tool call content items.
fn tool_content(items: &[Value]) -> (Option<String>, Option<ToolDiff>) {
    let mut texts = Vec::new();
    let mut diff = None;
    for item in items {
        match item.get("type").and_then(Value::as_str) {
            Some("content") => {
                if let Some(text) = item.get("content").and_then(block_text) {
                    texts.push(text);
                }
            }
            Some("diff") if diff.is_none() => {
                if let (Some(path), Some(new_text)) = (
                    item.get("path").and_then(Value::as_str),
                    item.get("newText").and_then(Value::as_str),
                ) {
                    diff = Some(ToolDiff {
                        path: path.to_owned(),
                        old_text: item
                            .get("oldText")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        new_text: new_text.to_owned(),
                    });
                }
            }
            _ => {}
        }
    }
    let text = (!texts.is_empty()).then(|| texts.join("\n"));
    (text, diff)
}

/// The pictures among a tool call's content. Only the bytes it carries are
/// read; a `uri` or a resource link beside them is left alone.
fn tool_images(session_id: &str, tool_call_id: &str, items: &[Value]) -> Option<AgentEvent> {
    use perihelion_core::assistant_image::{TOOL_IMAGES, tool_image};
    let images: Vec<_> = items
        .iter()
        .filter_map(|item| item.get("content"))
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("image"))
        .filter_map(|block| tool_image(block.get("data")?.as_str()?))
        .take(TOOL_IMAGES)
        .collect();
    (!images.is_empty()).then(|| AgentEvent::ToolImages {
        session_id: session_id.to_owned(),
        tool_call_id: tool_call_id.to_owned(),
        images,
    })
}

/// A path that resolves here the way the agent will resolve it.
fn checkable_path(value: &Value) -> Option<String> {
    let path = value.as_str()?;
    if path.trim().is_empty() || path.contains('\0') {
        return None;
    }
    if std::path::Path::new(path).is_absolute() {
        return Some(path.to_owned());
    }
    // `~`, a URL or drive prefix, or a backslash may name another file to the
    // agent than it does joined to the working directory.
    let scheme = path.split_once(':').is_some_and(|(head, _)| {
        head.starts_with(|c: char| c.is_ascii_alphabetic())
            && head
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    });
    let foreign = std::path::MAIN_SEPARATOR == '/' && path.contains('\\');
    (!path.starts_with('~') && !scheme && !foreign).then(|| path.to_owned())
}

/// Every file a tool call changes: every path named anywhere in it. `None`
/// when any part has no checkable path or a shape that isn't understood.
fn changed_paths(call: &Value) -> Option<Vec<String>> {
    /// A change naming more paths than this is not resolved one by one.
    const MAX: usize = 256;
    match call.get("locations") {
        None | Some(Value::Null) => {}
        Some(Value::Array(list)) => {
            if list.iter().any(|location| location.get("path").is_none()) {
                return None;
            }
        }
        Some(_) => return None,
    }
    match call.get("content") {
        None | Some(Value::Null) => {}
        Some(Value::Array(list)) => {
            for item in list {
                match item.get("type").and_then(Value::as_str) {
                    Some("content" | "terminal") => {}
                    // A list of `changes` can move or copy: not read here.
                    Some("diff")
                        if item.get("changes").is_none_or(Value::is_null)
                            && item.get("path").is_some_and(|path| !path.is_null()) => {}
                    _ => return None,
                }
            }
        }
        Some(_) => return None,
    }
    // What a command changes is not said by any path beside it.
    if !commands(call).is_empty() {
        return None;
    }
    let (mut found, understood) = every_path(call);
    let maybe = std::mem::take(&mut found.maybe);
    let maybe = maybe.into_iter().filter(|name| !found.paths.contains(name));
    let mut named = maybe.collect::<Vec<_>>();
    named.splice(0..0, found.paths);
    let paths = named
        .into_iter()
        .map(|path| checkable_path(&Value::from(path)))
        .collect::<Option<Vec<_>>>()?;
    (understood && paths.len() <= MAX).then_some(paths)
}

/// The keys of a raw input that hold a command.
const COMMAND_KEYS: [&str; 2] = ["command", "cmd"];
/// Every command the raw input of a tool call names. One that can't be read
/// is an empty text, which no allow rule approves.
fn commands(call: &Value) -> Vec<String> {
    let Some(input) = call.get("rawInput") else {
        return Vec::new();
    };
    COMMAND_KEYS
        .iter()
        .filter_map(|key| input.get(key).filter(|value| !value.is_null()))
        .map(|value| match value {
            Value::String(text) => text.clone(),
            Value::Array(words) => words
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()
                .map_or_else(String::new, |words| words.join(" ")),
            _ => String::new(),
        })
        .collect()
}

/// Keys of a raw input that name a file or folder without saying so.
const RAW_PATH_KEYS: [&str; 11] = [
    "cwd",
    "dest",
    "dir",
    "directory",
    "from",
    "root",
    "source",
    "src",
    "target",
    "to",
    "uri",
];

/// Keys that hold the text of the file being written, patch headers and all.
const FILE_TEXT_KEYS: [&str; 14] = [
    "after",
    "before",
    "content",
    "contents",
    "filetext",
    "newcontent",
    "newsource",
    "newstr",
    "newstring",
    "newtext",
    "oldcontent",
    "oldstr",
    "oldstring",
    "oldtext",
];

/// Keys that hold words about the change, which may also be a patch.
const TEXT_KEYS: [&str; 12] = [
    "code",
    "description",
    "explanation",
    "instruction",
    "instructions",
    "message",
    "prompt",
    "reason",
    "replace",
    "search",
    "text",
    "title",
];

/// Keys that hold an id: a slash in one names no file.
const ID_KEYS: [&str; 9] = [
    "approvalid",
    "callid",
    "cellid",
    "itemid",
    "sessionid",
    "threadid",
    "toolcallid",
    "tooluseid",
    "turnid",
];

/// Whether `text` could name a file, or is a patch that does.
fn may_name_a_file(text: &str) -> bool {
    text.contains(['/', '\\']) || text.starts_with('~') || text == ".." || text.contains("*** ")
}

/// The files the headers of a patch in `text` name; `None` when it is no patch.
fn patch_files(text: &str) -> Option<Vec<&str>> {
    let (mut files, mut patch, mut git) = (Vec::new(), false, false);
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed == "*** Begin Patch" {
            patch = true;
        } else if let Some(name) = [
            "*** Add File:",
            "*** Update File:",
            "*** Delete File:",
            "*** Move to:",
        ]
        .iter()
        .find_map(|header| trimmed.strip_prefix(header))
        {
            files.push(name.trim());
        } else if let Some(sides) = line.strip_prefix("diff --git ") {
            git = true;
            match sides.split_once(" b/") {
                Some((old, new)) => files.extend([old.strip_prefix("a/").unwrap_or(old), new]),
                None => files.push(sides),
            }
        } else if let Some(name) = ["rename from ", "rename to ", "copy from ", "copy to "]
            .iter()
            .find_map(|header| line.strip_prefix(header).filter(|_| git))
        {
            files.push(name);
        } else if let Some(old) = line.strip_prefix("--- ")
            && let Some(new) = lines.peek().and_then(|next| next.strip_prefix("+++ "))
        {
            lines.next();
            let [old, new] = [old, new].map(|side| side.split('\t').next().unwrap_or(side).trim());
            // `a/` and `b/` are git's own marks only when both sides have them.
            let marked = |side: &str, mark| side == "/dev/null" || side.starts_with(mark);
            let marks = marked(old, "a/") && marked(new, "b/");
            let sides = [old, new].into_iter().filter(|side| *side != "/dev/null");
            files.extend(sides.map(|side| if marks { &side[2..] } else { side }));
        }
    }
    (patch || !files.is_empty()).then_some(files)
}

/// The names a part of a tool call gives.
#[derive(Default)]
struct Found {
    /// Files it says it names, and names of protected files wherever they are.
    paths: Vec<String>,
    /// Short texts under keys that are not known, which may be file names:
    /// checked as paths of the change, but no permission rule reads them.
    maybe: BTreeSet<String>,
}

impl Found {
    /// A text of the raw input under a key that is not known. False when it
    /// could name a file elsewhere.
    fn unknown(&mut self, text: &str) -> bool {
        // A patch that no path sits beside names files this does not check.
        if let Some(files) = patch_files(text) {
            self.paths
                .extend(files.iter().map(|file| (*file).to_owned()));
            return false;
        }
        let name = text.trim();
        if !name.is_empty() && name.len() <= 255 && !name.contains(['\n', '\r']) {
            if names_protected(std::path::Path::new(name)) {
                self.paths.push(name.to_owned());
            } else if !may_name_a_file(name) {
                self.maybe.insert(name.to_owned());
            }
        }
        !may_name_a_file(text)
    }
}

/// Adds what `value` names under any key that holds paths, however deep.
/// False when one of them has a shape that isn't understood, and in the raw
/// input (`raw`), what the agent acts on, when a value under a key that is not
/// known could name a file. `keyed` is the file a map of changes lists `value`
/// under.
fn walk_paths(value: &Value, found: &mut Found, raw: bool, keyed: Option<&str>) -> bool {
    let mut understood = true;
    match value {
        Value::Array(list) => {
            for item in list {
                understood &= walk_paths(item, found, raw, None);
            }
        }
        Value::String(text) if raw => understood = found.unknown(text),
        Value::Object(map) => {
            let norm = |key: &str| key.replace(['_', '-'], "").to_ascii_lowercase();
            // The paths that say which file a text beside them belongs to.
            let beside: Vec<&str> = map
                .iter()
                .filter(|(key, _)| {
                    let key = norm(key);
                    key.ends_with("path") || matches!(key.as_str(), "file" | "filename")
                })
                .filter_map(|(_, value)| value.as_str())
                .collect();
            for (original, value) in map {
                let key = norm(original);
                if raw {
                    // A map keyed by files names them too.
                    understood &= !may_name_a_file(original);
                    if names_protected(std::path::Path::new(original)) {
                        found.paths.push(original.clone());
                    }
                }
                let named = key.ends_with("path")
                    || matches!(key.as_str(), "file" | "filename" | "destination")
                    || raw && RAW_PATH_KEYS.contains(&key.as_str());
                // A diff beside the path of its file is that file's text.
                let words = TEXT_KEYS.contains(&key.as_str())
                    || key == "unifieddiff"
                    || key == "diff" && !beside.is_empty();
                match value {
                    Value::Null => {}
                    Value::String(_) if FILE_TEXT_KEYS.contains(&key.as_str()) => {}
                    Value::String(_) if ID_KEYS.contains(&key.as_str()) => {}
                    // A patch is only text when it changes the file it sits by.
                    Value::String(text) if words => {
                        if raw && let Some(files) = patch_files(text) {
                            let own = |file: &str| beside.contains(&file) || keyed == Some(file);
                            if (beside.is_empty() && keyed.is_none())
                                || !files.iter().all(|file| own(file))
                            {
                                understood = false;
                                found.paths.extend(files.iter().map(|f| (*f).to_owned()));
                            }
                        }
                    }
                    Value::String(path) if named => found.paths.push(path.clone()),
                    _ if key.ends_with("path") => understood = false,
                    Value::Array(list) if key == "files" || key.ends_with("paths") => {
                        for item in list {
                            match item {
                                Value::String(path) => found.paths.push(path.clone()),
                                Value::Object(_) => {
                                    understood &= walk_paths(item, found, raw, None);
                                }
                                _ => understood = false,
                            }
                        }
                    }
                    // Changes keyed by the file they change, or listed.
                    Value::Object(changes) if key == "changes" => {
                        for (path, change) in changes {
                            found.paths.push(path.clone());
                            understood &= walk_paths(change, found, raw, Some(path));
                        }
                    }
                    Value::Array(_) if key == "changes" => {
                        understood &= walk_paths(value, found, raw, None);
                    }
                    // A patch in text names files this does not read.
                    _ if matches!(key.as_str(), "changes" | "files" | "patch" | "patchtext") => {
                        if raw && let Value::String(text) = value {
                            found.unknown(text);
                        }
                        understood = false;
                    }
                    _ => {
                        // The keys of a map under a key that is not known may
                        // be the files it writes.
                        if raw && let Value::Object(inner) = value {
                            for inner in inner.keys() {
                                understood &= found.unknown(inner);
                            }
                        }
                        understood &= walk_paths(value, found, raw, None);
                    }
                }
            }
        }
        _ => {}
    }
    understood
}

/// Every path any part of a tool call names, and whether all of it was read.
fn every_path(call: &Value) -> (Found, bool) {
    let mut found = Found::default();
    let mut understood = true;
    for part in ["locations", "content", "rawInput", "rawOutput", "_meta"] {
        let Some(value) = call.get(part) else {
            continue;
        };
        let raw = part == "rawInput";
        // A command is no file name: [`commands`] reads it.
        let input;
        let value = match value.as_object().filter(|_| raw) {
            Some(map) => {
                let mut map = map.clone();
                let is_words = |value: &Value| {
                    let words = value.as_array();
                    value.is_string() || words.is_some_and(|w| w.iter().all(Value::is_string))
                };
                map.retain(|key, value| !COMMAND_KEYS.contains(&key.as_str()) || !is_words(value));
                input = Value::Object(map);
                &input
            }
            None => value,
        };
        // An input written out as JSON is not read.
        let packed = |text: &str| text.trim_start().starts_with(['{', '[']);
        understood &= !(raw && value.as_str().is_some_and(packed));
        understood &= walk_paths(value, &mut found, raw, None);
    }
    (found, understood)
}

/// Every path any part of a tool call names, readable as a change or not.
fn named_paths(call: &Value) -> Vec<String> {
    let mut paths = every_path(call).0.paths;
    paths.retain(|path| !path.is_empty());
    paths
}

/// [`AgentEvent::ToolPaths`] for `call`, unless it says nothing about either.
fn tool_paths(call: &Value) -> Option<AgentEvent> {
    let tool_call_id = call.get("toolCallId")?.as_str()?.to_owned();
    let kind = call
        .get("kind")
        .and_then(|kind| ToolKind::deserialize(kind).ok());
    let paths = changed_paths(call);
    let (commands, named) = (commands(call), named_paths(call));
    if kind.is_none() && paths.as_ref().is_some_and(Vec::is_empty) && named.is_empty() {
        return None;
    }
    Some(AgentEvent::ToolPaths {
        tool_call_id,
        kind,
        paths,
        commands,
        named,
    })
}

/// The [`AgentEvent::ToolPaths`] of a `session/request_permission`.
pub(crate) fn permission_tool_paths(params: &Value) -> Option<AgentEvent> {
    tool_paths(params.get("toolCall")?)
}

fn flag(value: &Value, meta_key: &str) -> bool {
    value
        .get("_meta")
        .and_then(|meta| meta.get(meta_key))
        .and_then(Value::as_bool)
        == Some(true)
}

/// [`AgentEvent::McpCall`] for a tool call codex-acp marks as an MCP call.
fn mcp_call(call: &Value) -> Option<AgentEvent> {
    let id = str_field(call, "toolCallId")?;
    if let Some(report) = id.strip_prefix("mcp_startup.") {
        let server = report.split_once('.')?.0.to_owned();
        return Some(AgentEvent::McpUnavailable { server });
    }
    let input = flag(call, "is_mcp_tool_call").then(|| call.get("rawInput"))??;
    Some(AgentEvent::McpCall {
        tool_call_id: id,
        server: str_field(input, "server")?,
        tool: str_field(input, "tool")?,
    })
}

/// [`AgentEvent::McpApproval`] of a `session/request_permission`.
pub(crate) fn mcp_approval(params: &Value) -> Option<AgentEvent> {
    let call = params.get("toolCall")?;
    let tool_call_id = str_field(call, "toolCallId")?;
    if flag(params, "is_mcp_tool_approval") {
        return Some(AgentEvent::McpApproval {
            tool_call_id,
            named: None,
        });
    }
    let claude = call.get("_meta")?.get("claudeCode")?;
    let server = claude.get("mcpServer")?;
    // Servers handed over by the client read `dynamic`; one of the same name
    // from the user's or the repository's configuration does not.
    if str_field(server, "source")? != "dynamic" {
        return None;
    }
    let server = str_field(server, "name")?;
    let tool = str_field(claude, "toolName")?
        .strip_prefix(&format!("mcp__{server}__"))?
        .to_owned();
    Some(AgentEvent::McpApproval {
        tool_call_id,
        named: Some((server, tool)),
    })
}

/// Convert the params of a `session/update` notification into events.
///
/// The first prediction of a `prompt_suggestions_update`, or `None` to
/// withdraw the last one. A lone dash or ellipsis says nothing.
fn suggested_prompt(update: &Value) -> Option<String> {
    let text: String = update
        .pointer("/suggestions/0/prompt")?
        .as_array()?
        .iter()
        .filter_map(block_text)
        .collect();
    let text: String = text
        .trim()
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(2000)
        .collect();
    text.chars().any(char::is_alphanumeric).then_some(text)
}

/// Most characters kept of a subagent's title, its description and a message.
const SUBAGENT_TITLE: usize = 200;
const SUBAGENT_DESCRIPTION: usize = 2_000;
const SUBAGENT_MESSAGE: usize = 100_000;

/// A session id an agent names, short enough to keep.
pub(crate) fn session_name(value: &Value) -> Option<String> {
    let id = value.as_str()?;
    (!id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)).then(|| id.to_owned())
}

fn plain(value: Option<&Value>, most: usize) -> Option<String> {
    let text: String = value?
        .as_str()?
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(most)
        .collect();
    (!text.trim().is_empty()).then_some(text)
}

fn subagent_update(session_id: String, update: &Value) -> Option<AgentEvent> {
    let subagent_id = session_name(update.get("sessionId")?)?;
    // A session is not its own subagent.
    if subagent_id == session_id {
        return None;
    }
    let state = update.get("state").and_then(|state| {
        Some(match state.get("state")?.as_str()? {
            "running" => SubagentState::Running,
            "requires_action" => SubagentState::RequiresAction,
            "idle" => SubagentState::Idle(plain(state.get("stopReason"), 64)),
            _ => SubagentState::Unknown,
        })
    });
    Some(AgentEvent::Subagent {
        session_id,
        subagent_id,
        title: plain(update.get("title"), SUBAGENT_TITLE),
        description: plain(update.get("description"), SUBAGENT_DESCRIPTION),
        state,
    })
}

fn session_message(session_id: String, update: &Value) -> Option<AgentEvent> {
    let content = update.get("content")?;
    let text = match content.as_array() {
        Some(blocks) => blocks
            .iter()
            .filter_map(block_text)
            .collect::<Vec<_>>()
            .join("\n"),
        None => block_text(content)?,
    };
    let text: String = text.chars().take(SUBAGENT_MESSAGE).collect();
    (!text.is_empty()).then(|| AgentEvent::SessionMessage {
        session_id,
        sender: update.get("senderSessionId").and_then(session_name),
        recipient: update.get("recipientSessionId").and_then(session_name),
        text,
    })
}

/// Returns an empty list for unknown update kinds and malformed payloads.
pub(crate) fn session_update_events(params: &Value) -> Vec<AgentEvent> {
    let Ok(UpdateParams { session_id, update }) =
        serde_json::from_value::<UpdateParams>(params.clone())
    else {
        log::debug!("ignoring session/update without sessionId/update");
        return Vec::new();
    };
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let is_tool = matches!(kind.as_str(), "tool_call" | "tool_call_update");
    let paths = is_tool.then(|| tool_paths(&update)).flatten();
    let mcp = is_tool.then(|| mcp_call(&update)).flatten();
    let events = match kind.as_str() {
        "agent_message_chunk" => update
            .get("content")
            .and_then(block_text)
            .map(|text| vec![AgentEvent::MessageChunk { session_id, text }]),
        "subagent_update" => subagent_update(session_id, &update).map(|event| vec![event]),
        "session_message" | "session_message_chunk" => {
            session_message(session_id, &update).map(|event| vec![event])
        }
        "available_commands_update" => update
            .get("availableCommands")
            .and_then(Value::as_array)
            .map(|list| {
                let commands = list
                    .iter()
                    .filter_map(|c| serde_json::from_value::<AgentCommand>(c.clone()).ok())
                    // A name with a space could never be typed as one command.
                    .filter(|c| !c.name.is_empty() && !c.name.contains(char::is_whitespace))
                    .collect();
                vec![AgentEvent::CommandsUpdated {
                    session_id,
                    commands,
                }]
            }),
        "prompt_suggestions_update" => Some(vec![AgentEvent::PromptSuggested {
            session_id,
            text: suggested_prompt(&update),
        }]),
        "agent_thought_chunk" => update
            .get("content")
            .and_then(block_text)
            .map(|text| vec![AgentEvent::ThoughtChunk { session_id, text }]),
        "tool_call" => serde_json::from_value::<ToolCallWire>(update)
            .ok()
            .map(|t| {
                let (content_text, diff) = tool_content(&t.content);
                let locations = t
                    .locations
                    .iter()
                    .filter_map(|l| l.get("path").and_then(Value::as_str).map(str::to_owned))
                    .collect();
                let mut events = vec![AgentEvent::ToolCall {
                    session_id: session_id.clone(),
                    tool_call_id: t.tool_call_id.clone(),
                    title: t.title,
                    kind: t.kind,
                    status: t.status,
                    raw_input: t.raw_input,
                    locations,
                }];
                let images = tool_images(&session_id, &t.tool_call_id, &t.content);
                // The ToolCall event has no content fields; surface initial
                // content as an update so diffs and output are not lost.
                if content_text.is_some() || diff.is_some() {
                    events.push(AgentEvent::ToolCallUpdate {
                        session_id,
                        tool_call_id: t.tool_call_id,
                        status: None,
                        title: None,
                        content_text,
                        diff,
                    });
                }
                events.extend(images);
                events
            }),
        "tool_call_update" => serde_json::from_value::<ToolCallUpdateWire>(update)
            .ok()
            .map(|t| {
                let (content_text, diff) = t.content.as_deref().map_or((None, None), tool_content);
                let images = t
                    .content
                    .as_deref()
                    .and_then(|content| tool_images(&session_id, &t.tool_call_id, content));
                let update = AgentEvent::ToolCallUpdate {
                    session_id,
                    tool_call_id: t.tool_call_id,
                    status: t.status,
                    title: t.title,
                    content_text,
                    diff,
                };
                std::iter::once(update).chain(images).collect()
            }),
        "plan" => serde_json::from_value::<PlanWire>(update).ok().map(|p| {
            let entries = p
                .entries
                .into_iter()
                .map(|e| PlanEntry {
                    content: e.content,
                    status: e.status,
                })
                .collect();
            vec![AgentEvent::Plan {
                session_id,
                entries,
            }]
        }),
        "usage_update" => serde_json::from_value::<UsageWire>(update).ok().map(|u| {
            vec![AgentEvent::Usage {
                session_id,
                used_tokens: u.used,
                context_window: u.size,
                cost: u.cost.map(|c| UsageCost {
                    amount: c.amount,
                    currency: c.currency,
                }),
            }]
        }),
        "config_option_update" => update.get("configOptions").map(|c| {
            vec![AgentEvent::ConfigOptionsUpdated {
                session_id,
                config_options: parse_config_options(c),
            }]
        }),
        "current_mode_update" => str_field(&update, "currentModeId")
            .or_else(|| str_field(&update, "modeId"))
            .map(|mode_id| {
                vec![AgentEvent::ModeUpdated {
                    session_id,
                    mode_id,
                }]
            }),
        other => {
            log::debug!("ignoring session/update kind `{other}`");
            None
        }
    };
    let mut events = events.unwrap_or_default();
    if !events.is_empty() {
        events.extend(paths);
        events.extend(mcp);
    }
    events
}

/// Parsed `session/request_permission` parameters.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PermissionParams {
    pub(crate) session_id: String,
    tool_call: PermissionToolCall,
    #[serde(default)]
    options: Vec<PermissionOptionWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionToolCall {
    tool_call_id: String,
    #[serde(default)]
    title: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionOptionWire {
    option_id: String,
    name: String,
    kind: PermissionKind,
}

impl PermissionParams {
    /// Build the event for this request under the client-side `request_id`.
    pub(crate) fn into_event(self, request_id: String) -> AgentEvent {
        AgentEvent::PermissionRequest {
            request_id,
            session_id: self.session_id,
            tool_call_id: self.tool_call.tool_call_id,
            title: self.tool_call.title.unwrap_or_default(),
            options: self
                .options
                .into_iter()
                .map(|o| PermissionOption {
                    id: o.option_id,
                    label: o.name,
                    kind: o.kind,
                })
                .collect(),
        }
    }
}

/// Parsed `fs/read_text_file` parameters.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReadParams {
    pub(crate) session_id: String,
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) line: Option<u32>,
    #[serde(default)]
    pub(crate) limit: Option<u32>,
}

/// The parts of an `initialize` result this client uses.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InitializeResult {
    pub(crate) protocol_version: u32,
    #[serde(default)]
    agent_capabilities: AgentCapabilities,
    #[serde(default)]
    agent_info: Option<AgentInfo>,
    #[serde(default)]
    auth_methods: Vec<AuthMethodWire>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AgentCapabilities {
    #[serde(default)]
    load_session: bool,
    #[serde(default)]
    prompt_capabilities: PromptCapabilities,
    #[serde(default)]
    session_capabilities: SessionCapabilities,
    #[serde(default)]
    mcp_capabilities: McpCapabilities,
    /// Auth capabilities such as `{"logout": {}}`; kept raw, not used yet.
    #[allow(dead_code)]
    #[serde(default)]
    auth: Option<Value>,
}

#[derive(Deserialize)]
struct AuthMethodWire {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: Option<String>,
    /// `agent` (the default), `terminal`, or a kind this client doesn't know.
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: std::collections::BTreeMap<String, String>,
}

/// `agentCapabilities.sessionCapabilities`: each present (non-null) key
/// enables the matching `session/*` method.
#[derive(Deserialize, Default)]
struct SessionCapabilities {
    #[serde(default)]
    resume: Option<Value>,
    #[serde(default)]
    list: Option<Value>,
}

/// Which remote MCP transports the agent can connect to.
#[derive(Deserialize, Default)]
struct McpCapabilities {
    #[serde(default)]
    http: bool,
    #[serde(default)]
    sse: bool,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PromptCapabilities {
    #[serde(default)]
    image: bool,
    #[serde(default)]
    audio: bool,
}

#[derive(Deserialize)]
struct AgentInfo {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
}

impl InitializeResult {
    pub(crate) fn can_load_session(&self) -> bool {
        self.agent_capabilities.load_session
    }

    /// Whether the agent advertised `sessionCapabilities.resume`.
    pub(crate) fn can_resume_session(&self) -> bool {
        self.agent_capabilities
            .session_capabilities
            .resume
            .is_some()
    }

    /// Whether the agent advertised `sessionCapabilities.list`.
    pub(crate) fn can_list_sessions(&self) -> bool {
        self.agent_capabilities.session_capabilities.list.is_some()
    }

    /// `(http, sse)` of `agentCapabilities.mcpCapabilities`.
    pub(crate) fn mcp_transports(&self) -> (bool, bool) {
        let mcp = &self.agent_capabilities.mcp_capabilities;
        (mcp.http, mcp.sse)
    }

    pub(crate) fn supports_images(&self) -> bool {
        self.agent_capabilities.prompt_capabilities.image
    }

    pub(crate) fn supports_audio(&self) -> bool {
        self.agent_capabilities.prompt_capabilities.audio
    }

    /// The sign-in methods the agent advertised; the name falls back to the
    /// id. Methods of a kind this client can't run (such as `env_var`) are
    /// left out.
    pub(crate) fn auth_methods(&self) -> Vec<AuthMethod> {
        self.auth_methods
            .iter()
            .filter(|m| matches!(m.kind.as_deref(), None | Some("agent" | "terminal")))
            .map(|m| AuthMethod {
                id: m.id.clone(),
                name: if m.name.is_empty() {
                    m.id.clone()
                } else {
                    m.name.clone()
                },
                description: m.description.clone(),
                terminal: (m.kind.as_deref() == Some("terminal")).then(|| TerminalAuth {
                    args: m.args.clone(),
                    env: m.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                }),
            })
            .collect()
    }

    /// `(name, version)` from `agentInfo`, falling back to `fallback_name`.
    pub(crate) fn agent(&self, fallback_name: &str) -> (String, String) {
        match &self.agent_info {
            Some(info) if !info.name.is_empty() => (info.name.clone(), info.version.clone()),
            Some(info) => (fallback_name.to_owned(), info.version.clone()),
            None => (fallback_name.to_owned(), String::new()),
        }
    }
}

/// One page of a `session/list` result.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListSessionsResult {
    #[serde(default)]
    pub(crate) sessions: Vec<SessionInfoWire>,
    #[serde(default)]
    pub(crate) next_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionInfoWire {
    pub(crate) session_id: String,
    #[serde(default)]
    pub(crate) cwd: Option<PathBuf>,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) updated_at: Option<String>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn events(update: Value) -> Vec<AgentEvent> {
        session_update_events(&json!({"sessionId": "s1", "update": update}))
    }

    #[test]
    fn message_and_thought_chunks() {
        let e = events(
            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "hi"}}),
        );
        assert_eq!(
            e,
            vec![AgentEvent::MessageChunk {
                session_id: "s1".into(),
                text: "hi".into()
            }]
        );
        let e = events(
            json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "hm"}}),
        );
        assert_eq!(
            e,
            vec![AgentEvent::ThoughtChunk {
                session_id: "s1".into(),
                text: "hm".into()
            }]
        );
    }

    #[test]
    fn unknown_and_malformed_updates_are_ignored() {
        assert!(events(json!({"sessionUpdate": "from_the_future", "x": 1})).is_empty());
        assert!(events(json!({"nothing": true})).is_empty());
        assert!(events(json!({"sessionUpdate": "tool_call"})).is_empty());
        assert!(
            events(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "image"}}))
                .is_empty()
        );
        assert!(session_update_events(&json!("garbage")).is_empty());
    }

    #[test]
    fn a_tool_calls_pictures_come_from_its_bytes_alone() {
        const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
        let block = |content: Value| json!({"type": "content", "content": content});
        let got = events(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
            "content": [
                block(json!({"type": "image", "mimeType": "text/plain", "data": PNG,
                             "uri": "/etc/passwd"})),
                block(json!({"type": "resource_link", "uri": "/tmp/x.png", "name": "x"})),
                block(json!({"type": "image", "mimeType": "image/png", "data": "bm90IGFuIGltYWdl"})),
            ],
        }));
        let [
            AgentEvent::ToolCallUpdate { .. },
            AgentEvent::ToolImages { images, .. },
        ] = &got[..]
        else {
            panic!("{got:?}");
        };
        assert_eq!(images.len(), 1);
        // Typed by its bytes, whatever the agent called it.
        assert_eq!(images[0].mime, "image/png");
    }

    #[test]
    fn tool_call_with_unknown_kind_and_initial_diff() {
        let e = events(json!({
            "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Edit", "kind": "teleport",
            "status": "in_progress", "rawInput": {"a": 1}, "locations": [{"path": "/w/a.rs", "line": 3}],
            "content": [{"type": "diff", "path": "/w/a.rs", "oldText": null, "newText": "x"}],
            "extraField": true
        }));
        assert_eq!(e.len(), 3);
        assert!(
            matches!(&e[2], AgentEvent::ToolPaths { paths: Some(p), .. } if p == &["/w/a.rs", "/w/a.rs"])
        );
        assert!(
            matches!(&e[0], AgentEvent::ToolCall { kind: ToolKind::Other, status: ToolStatus::InProgress, locations, .. } if locations == &["/w/a.rs"])
        );
        assert!(
            matches!(&e[1], AgentEvent::ToolCallUpdate { diff: Some(d), .. } if d.old_text.is_none() && d.new_text == "x")
        );
    }

    #[test]
    fn mcp_tools_are_told_by_what_the_adapter_states() {
        let call = json!({"toolCallId": "c1", "_meta": {"is_mcp_tool_call": true},
                          "rawInput": {"server": "perihelion", "tool": "list_chats"}});
        assert!(matches!(mcp_call(&call),
            Some(AgentEvent::McpCall { server, tool, .. }) if server == "perihelion" && tool == "list_chats"));
        assert!(matches!(
            mcp_call(&json!({"toolCallId": "mcp_startup.perihelion.5-a", "status": "failed"})),
            Some(AgentEvent::McpUnavailable { server }) if server == "perihelion"
        ));
        // A title or an input alone says nothing.
        assert!(
            mcp_call(
                &json!({"toolCallId": "c1", "title": "perihelion: list_chats",
                                 "rawInput": {"server": "perihelion", "tool": "list_chats"}})
            )
            .is_none()
        );
        let codex =
            json!({"_meta": {"is_mcp_tool_approval": true}, "toolCall": {"toolCallId": "c1"}});
        assert!(matches!(
            mcp_approval(&codex),
            Some(AgentEvent::McpApproval { named: None, .. })
        ));
        let claude = |source: &str, tool: &str| {
            mcp_approval(
                &json!({"toolCall": {"toolCallId": "c1", "_meta": {"claudeCode": {
                "toolName": tool, "mcpServer": {"name": "perihelion", "source": source}}}}}),
            )
        };
        assert!(matches!(claude("dynamic", "mcp__perihelion__list_chats"),
            Some(AgentEvent::McpApproval { named: Some((s, t)), .. }) if s == "perihelion" && t == "list_chats"));
        assert!(claude("project", "mcp__perihelion__list_chats").is_none());
        assert!(claude("dynamic", "mcp__other__list_chats").is_none());
        assert!(
            mcp_approval(&json!({"toolCall": {"toolCallId": "c1",
            "title": "mcp__perihelion__list_chats"}}))
            .is_none()
        );
    }

    #[test]
    fn changed_paths_are_all_or_nothing() {
        let call = json!({
            "locations": [{"path": "a.rs"}],
            "content": [{"type": "content", "content": {}}, {"type": "diff", "path": "/w/b.rs"}],
            "rawInput": {"file_path": "c.rs"}
        });
        assert_eq!(
            changed_paths(&call),
            Some(vec!["a.rs".into(), "/w/b.rs".into(), "c.rs".into()])
        );
        // A command beside the paths leaves the change unread.
        for input in [
            json!({"command": "x"}),
            json!({"cmd": ["sh", "-c", "x"]}),
            json!({"command": {"run": "x"}}),
        ] {
            let mut call = call.clone();
            call["rawInput"] = input;
            assert_eq!(changed_paths(&call), None, "{call}");
        }
        assert_eq!(changed_paths(&json!({})), Some(Vec::new()));
        for unreadable in [
            json!({"locations": [{"line": 1}]}),
            json!({"locations": "a.rs"}),
            json!({"locations": [{"path": "~/a"}]}),
            json!({"locations": [{"path": "file:///a"}]}),
            json!({"locations": [{"path": "a\u{0}"}]}),
            json!({"locations": [{"path": " "}]}),
            json!({"content": [{"type": "diff", "changes": []}]}),
            json!({"content": [{"type": "patch"}]}),
            json!({"rawInput": {"path": 1}}),
        ] {
            assert_eq!(changed_paths(&unreadable), None, "{unreadable}");
        }
    }

    #[test]
    fn a_path_named_anywhere_in_a_call_is_one_it_changes() {
        let call = |input: Value| json!({"locations": [{"path": "a.rs"}], "rawInput": input});
        for input in [
            json!({"changes": {"/etc/b": {"type": "update"}}}),
            json!({"changes": {"a.rs": {"move_path": "/etc/b"}}}),
            json!({"changes": [{"path": "a.rs", "movePath": "/etc/b"}]}),
            json!({"move_path": "/etc/b"}),
            json!({"filepath": "a.rs", "files": [{"filePath": "a.rs", "movePath": "/etc/b"}]}),
            json!({"edits": [{"new_path": "/etc/b"}]}),
        ] {
            let paths = changed_paths(&call(input.clone())).unwrap_or_default();
            assert!(
                paths.iter().any(|path| path == "/etc/b"),
                "{input} {paths:?}"
            );
        }
        for input in [
            json!({"changes": "a.rs"}),
            json!({"changes": {"a.rs": {"move_path": 1}}}),
            json!({"changes": {"~/b": {}}}),
            json!({"files": [1]}),
            json!({"patchText": "*** Move to: /etc/b"}),
        ] {
            assert_eq!(changed_paths(&call(input.clone())), None, "{input}");
        }
    }

    #[test]
    fn a_path_under_a_key_that_is_not_known_is_never_passed_over() {
        let call = |input: Value| json!({"locations": [{"path": "a.rs"}], "rawInput": input});
        // Keys that name a file are read as one, so it is checked.
        for key in ["dest", "target", "to", "uri", "source", "cwd", "grant_dir"] {
            let paths = changed_paths(&call(json!({ key: "/etc/b" })));
            let checked = paths
                .as_ref()
                .is_none_or(|p| p.iter().any(|p| p == "/etc/b"));
            assert!(checked, "{key} {paths:?}");
        }
        assert_eq!(changed_paths(&call(json!({"uri": "file:///etc/b"}))), None);
        for input in [
            json!({"input": "*** Begin Patch\n*** Update File: /etc/b"}),
            json!({"input": "*** Begin Patch\n*** Add File: b"}),
            json!({"diff": "--- /etc/b"}),
            json!({"elsewhere": "../b"}),
            json!({"elsewhere": "~b"}),
            json!({"list": ["/etc/b"]}),
            json!({"writes": {"/etc/b": "x"}}),
            json!({"options": {"output": "C:\\b"}}),
            json!("*** Update File: /etc/b"),
        ] {
            assert_eq!(changed_paths(&call(input.clone())), None, "{input}");
        }
        // What the agents' own edit tools send: text may hold any slash.
        for input in [
            json!({"file_path": "a.rs", "old_string": "// a/b", "new_string": "*** ../x",
                   "replace_all": true}),
            json!({"file_path": "a.rs", "content": "see /etc/b", "description": "w/o"}),
            json!({"file_path": "a.rs", "edits": [{"old_string": "/", "new_string": "\\"}]}),
            json!({"notebook_path": "a.ipynb", "new_source": "a/b", "cell_type": "code"}),
            json!({"filepath": "a.rs", "diff": "--- a.rs\n+++ a.rs"}),
            json!({"changes": {"a.rs": {"type": "update", "unified_diff": "-a/b"}}}),
        ] {
            let paths = changed_paths(&call(input.clone()));
            assert!(
                paths.is_some_and(|p| !p.iter().any(|p| p == "/etc/b")),
                "{input}"
            );
        }
    }

    #[test]
    fn a_file_name_under_an_unknown_key_is_checked() {
        let call = |input: Value| json!({"locations": [{"path": "a.rs"}], "rawInput": input});
        for (input, name) in [
            (json!({"file_path": "a.rs", "new_name": ".envrc"}), ".envrc"),
            (json!({"output": "opencode.json"}), "opencode.json"),
            (json!({"filenames": [".mcp.json"]}), ".mcp.json"),
            (json!({"writes": {".envrc": "x"}}), ".envrc"),
        ] {
            let call = call(input);
            // Named, so it is protected under every mode and rule.
            assert!(named_paths(&call).iter().any(|p| p == name), "{call}");
            let paths = changed_paths(&call).unwrap_or_default();
            assert!(paths.iter().any(|p| p == name), "{call} {paths:?}");
        }
        // Any other short text is checked as a path, but no rule reads it.
        for input in [json!({"new_name": "link"}), json!({"writes": {"link": 1}})] {
            let call = call(input);
            let paths = changed_paths(&call).unwrap_or_default();
            assert!(paths.iter().any(|p| p == "link"), "{call} {paths:?}");
            assert_eq!(named_paths(&call), ["a.rs"], "{call}");
        }
        // Under `command` too, unless it is one.
        let command = call(json!({"command": {"path": ".envrc"}}));
        assert_eq!(named_paths(&command), ["a.rs", ".envrc"]);
        let patch = "*** Begin Patch\n*** Update File: /etc/b";
        let unified = "--- /etc/b\n+++ /etc/b\n@@ -1 +1 @@";
        for input in [
            json!({"text": patch}),
            json!({"unified_diff": unified}),
            json!({"file_path": "a.rs", "text": unified}),
            json!({"file_path": "a.rs", "unified_diff": "diff --git a/a.rs b/a.rs\nrename to b"}),
            json!({"diff": "a", "path": null, "unified_diff": unified}),
            json!({"diff": "--- a.rs\n+++ a.rs", "path": null}),
            json!({"changes": {"a.rs": {"unified_diff": unified}}}),
            json!({"writes": {"/etc/mypath": "x"}}),
            json!({"/etc/mypath": "x"}),
            json!("{\"path\":\".envrc\"}"),
        ] {
            assert_eq!(changed_paths(&call(input.clone())), None, "{input}");
        }
    }

    /// What the preset agents' edit tools send, with slashes in their texts and
    /// ids.
    #[test]
    fn ordinary_edits_do_not_start_to_ask() {
        for input in [
            json!({"file_path": "/w/a.rs", "old_string": "a/b", "new_string": "--- x\n+++ y"}),
            json!({"file_path": "/w/a.patch", "content": "*** Begin Patch\n*** Add File: /etc/b"}),
            json!({"notebook_path": "/w/a.ipynb", "cell_id": "c/1", "new_source": "a/b",
                   "cell_type": "code", "edit_mode": "replace"}),
            json!({"call_id": "call/1", "turn_id": "t/1", "reason": "read a/b",
                   "changes": {"/w/a.rs": {"type": "update", "move_path": null,
                                           "unified_diff": "@@ -1 +1 @@\n-a/b\n+c/d"}}}),
            json!({"itemId": "i/1", "threadId": "t/1", "toolUseId": "u:1", "session_id": "s/1",
                   "before": "a/b", "after": "c/d", "filePath": "/w/a.rs"}),
            // OpenCode asks with the file and its diff.
            json!({"filepath": "/w/a.rs",
                   "diff": "Index: /w/a.rs\n===\n--- /w/a.rs\t\n+++ /w/a.rs\t\n@@ -1 +1 @@"}),
            json!({"file_path": "src/a.rs", "diff": "--- a/src/a.rs\n+++ b/src/a.rs"}),
        ] {
            let call = json!({"locations": [{"path": "/w/a.rs"}], "rawInput": input});
            let paths = changed_paths(&call);
            assert!(
                paths
                    .as_ref()
                    .is_some_and(|p| !p.iter().any(|p| p == "/etc/b")),
                "{call} {paths:?}"
            );
        }
    }

    #[test]
    fn every_command_and_path_of_a_call_is_named() {
        let call = json!({
            "toolCallId": "t1",
            "locations": [{"path": "~/a"}],
            "content": [{"type": "diff", "changes": [{"oldPath": "b", "newPath": "c"}]}],
            "rawInput": {"command": ["rm", "-rf"], "cmd": "ls", "path": "d",
                         "changes": {"e": {}}}
        });
        assert_eq!(commands(&call), ["rm -rf", "ls"]);
        let mut named = named_paths(&call);
        named.sort();
        assert_eq!(named, ["b", "c", "d", "e", "~/a"]);
        assert_eq!(commands(&json!({"rawInput": {"command": 1}})), [""]);
    }

    #[test]
    fn tool_call_update_joins_text_content() {
        let e = events(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
            "content": [
                {"type": "content", "content": {"type": "text", "text": "a"}},
                {"type": "terminal", "terminalId": "x"},
                {"type": "content", "content": {"type": "text", "text": "b"}}
            ]
        }));
        assert!(
            matches!(&e[0], AgentEvent::ToolCallUpdate { status: Some(ToolStatus::Completed), content_text: Some(t), .. } if t == "a\nb")
        );
    }

    #[test]
    fn plan_and_usage() {
        let e = events(
            json!({"sessionUpdate": "plan", "entries": [{"content": "a", "priority": "high", "status": "in_progress"}]}),
        );
        assert_eq!(
            e,
            vec![AgentEvent::Plan {
                session_id: "s1".into(),
                entries: vec![PlanEntry {
                    content: "a".into(),
                    status: PlanStatus::InProgress
                }],
            }]
        );
        let e = events(json!({"sessionUpdate": "usage_update", "used": 5, "size": 10}));
        assert_eq!(
            e,
            vec![AgentEvent::Usage {
                session_id: "s1".into(),
                used_tokens: 5,
                context_window: 10,
                cost: None,
            }]
        );
        let e = events(json!({
            "sessionUpdate": "usage_update",
            "used": 5,
            "size": 10,
            "cost": {"amount": 0.25, "currency": "USD"}
        }));
        assert_eq!(
            e,
            vec![AgentEvent::Usage {
                session_id: "s1".into(),
                used_tokens: 5,
                context_window: 10,
                cost: Some(UsageCost {
                    amount: 0.25,
                    currency: "USD".into()
                }),
            }]
        );
    }

    #[test]
    fn session_config_parses_models_modes_and_options() {
        let c = parse_session_config(&json!({
            "sessionId": "s1",
            "models": {"currentModelId": "m2", "availableModels": [
                {"modelId": "m1", "name": "One", "description": "fast"},
                {"modelId": "m2"},
                {"name": "no id"}
            ]},
            "modes": {"currentModeId": "ask", "availableModes": [
                {"id": "ask", "name": "Ask"}, {"id": "code", "name": "Code", "description": "d"}
            ]},
            "configOptions": [
                {"id": "level", "name": "Level", "category": "thought_level", "type": "select",
                 "currentValue": "low", "options": [
                    {"value": "low", "name": "Low"}, {"value": "high", "name": "High", "description": "x"}]},
                {"id": "flag", "name": "Flag", "type": "boolean", "currentValue": true},
                {"name": "no id"}
            ]
        }));
        assert_eq!(c.current_model_id.as_deref(), Some("m2"));
        assert_eq!(c.available_models.len(), 2);
        assert_eq!(c.available_models[0].description.as_deref(), Some("fast"));
        assert_eq!(c.available_models[1].name, "m2");
        assert_eq!(c.current_mode_id.as_deref(), Some("ask"));
        assert_eq!(c.available_modes[1].description.as_deref(), Some("d"));
        assert_eq!(c.config_options.len(), 1);
        let level = &c.config_options[0];
        assert_eq!(level.category.as_deref(), Some("thought_level"));
        assert_eq!(level.current_value, "low");
        assert_eq!(level.options.len(), 2);
        assert_eq!(level.options[1].description.as_deref(), Some("x"));
        assert!(level.options.iter().all(|o| o.group.is_none()));
    }

    #[test]
    fn grouped_config_options_are_flattened_with_group_labels() {
        let o = parse_config_options(&json!([{
            "id": "model", "name": "Model", "type": "select", "currentValue": "a",
            "options": [
                {"group": "g1", "name": "Group One", "options": [{"value": "a", "name": "A"}]},
                {"group": "g2", "options": [{"value": "b", "name": "B"}]},
                {"value": "c", "name": "C"}
            ]
        }]));
        let groups: Vec<_> = o[0]
            .options
            .iter()
            .map(|x| (x.value.as_str(), x.group.as_deref()))
            .collect();
        assert_eq!(
            groups,
            [("a", Some("Group One")), ("b", Some("g2")), ("c", None)]
        );
    }

    #[test]
    fn a_prompt_suggestion_is_read_and_withdrawn() {
        let update = |suggestions: Value| {
            events(
                json!({"sessionUpdate": "prompt_suggestions_update", "suggestions": suggestions}),
            )
        };
        let text = |events: Vec<AgentEvent>| match &events[..] {
            [AgentEvent::PromptSuggested { text, .. }] => text.clone(),
            other => panic!("{other:?}"),
        };
        let one = json!([{"prompt": [{"type": "text", "text": " run the tests\u{7} "}]}]);
        assert_eq!(text(update(one)).as_deref(), Some("run the tests"));
        assert_eq!(text(update(json!([]))), None);
        let nothing = json!([{"prompt": [{"type": "text", "text": "…"}]}]);
        assert_eq!(text(update(nothing)), None);
    }

    #[test]
    fn initialize_result_parses_auth_methods() {
        let init: InitializeResult = serde_json::from_value(json!({
            "protocolVersion": 1,
            "agentCapabilities": {"auth": {"logout": {}}},
            "authMethods": [
                {"id": "oauth-personal", "name": "Google OAuth", "description": "Sign in"},
                {"id": "gemini-api-key"}
            ]
        }))
        .expect("parses");
        assert_eq!(
            init.auth_methods(),
            vec![
                AuthMethod {
                    id: "oauth-personal".into(),
                    name: "Google OAuth".into(),
                    description: Some("Sign in".into()),
                    terminal: None,
                },
                AuthMethod {
                    id: "gemini-api-key".into(),
                    name: "gemini-api-key".into(),
                    description: None,
                    terminal: None,
                },
            ]
        );
        assert!(init.agent_capabilities.auth.is_some());
        let bare: InitializeResult =
            serde_json::from_value(json!({"protocolVersion": 1})).expect("parses");
        assert!(bare.auth_methods().is_empty());
    }

    #[test]
    fn terminal_auth_methods_keep_their_args_and_env_and_unknown_kinds_are_dropped() {
        let init: InitializeResult = serde_json::from_value(json!({
            "protocolVersion": 1,
            "authMethods": [
                {"id": "agent-login", "name": "Agent login", "type": "agent"},
                {"id": "term", "name": "Log in from the terminal", "type": "terminal",
                 "args": ["--login"], "env": {"ACP_INTERACTIVE_LOGIN": "1"}},
                {"id": "key", "name": "API key", "type": "env_var", "vars": [{"name": "K"}]}
            ]
        }))
        .expect("parses");
        let methods = init.auth_methods();
        assert_eq!(methods.len(), 2);
        assert_eq!(methods[0].terminal, None);
        assert_eq!(
            methods[1].terminal,
            Some(TerminalAuth {
                args: vec!["--login".into()],
                env: vec![("ACP_INTERACTIVE_LOGIN".into(), "1".into())],
            })
        );
    }

    #[test]
    fn empty_result_gives_empty_session_config() {
        assert!(parse_session_config(&json!({"sessionId": "s1"})).is_empty());
        assert!(parse_session_config(&Value::Null).is_empty());
    }

    #[test]
    fn config_and_mode_updates() {
        let e = events(
            json!({"sessionUpdate": "config_option_update", "configOptions": [
                {"id": "level", "name": "Level", "currentValue": "high", "options": [{"value": "high", "name": "High"}]}
            ]}),
        );
        assert!(
            matches!(&e[..], [AgentEvent::ConfigOptionsUpdated { session_id, config_options }]
            if session_id == "s1" && config_options[0].current_value == "high")
        );
        let e = events(json!({"sessionUpdate": "current_mode_update", "currentModeId": "code"}));
        assert_eq!(
            e,
            vec![AgentEvent::ModeUpdated {
                session_id: "s1".into(),
                mode_id: "code".into()
            }]
        );
        assert!(events(json!({"sessionUpdate": "current_mode_update"})).is_empty());
        assert!(events(json!({"sessionUpdate": "config_option_update"})).is_empty());
    }

    #[test]
    fn partial_subagent_messages_say_nothing_or_only_what_they_hold() {
        for update in [
            json!({"sessionUpdate": "subagent_update"}),
            json!({"sessionUpdate": "subagent_update", "sessionId": ""}),
            json!({"sessionUpdate": "subagent_update", "sessionId": 4}),
            // A session is not its own subagent.
            json!({"sessionUpdate": "subagent_update", "sessionId": "s1"}),
            json!({"sessionUpdate": "session_message", "messageId": "m"}),
            json!({"sessionUpdate": "session_message", "content": []}),
        ] {
            assert!(events(update.clone()).is_empty(), "{update}");
        }
        let odd = events(json!({"sessionUpdate": "subagent_update", "sessionId": "c",
            "title": "a\u{7}b", "state": {"state": "from_the_future"}}));
        assert!(matches!(
            odd.as_slice(),
            [AgentEvent::Subagent { title: Some(title), state: Some(SubagentState::Unknown), .. }]
                if title == "ab"
        ));
    }

    #[test]
    fn available_commands_are_read_from_session_updates() {
        let events = session_update_events(&json!({
            "sessionId": "s",
            "update": {
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    { "name": "compact", "description": "Free up context", "input": null },
                    { "name": "$deploy" },
                    { "name": "two words" },
                    { "description": "no name" },
                ],
            },
        }));
        let [AgentEvent::CommandsUpdated { commands, .. }] = events.as_slice() else {
            panic!("{events:?}");
        };
        let names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["compact", "$deploy"]);
        assert_eq!(commands[0].description, "Free up context");
    }
}
