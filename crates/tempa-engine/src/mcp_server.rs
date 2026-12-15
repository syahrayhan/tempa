//! Tempa's own MCP server, handed to every agent session when
//! `share_chats_with_agents` is on: agents can search and read the user's
//! earlier Tempa chats, in any project and with any agent.
//!
//! It speaks MCP over stdio (one JSON-RPC message per line) and only reads.
//! The desktop app runs it as `<tempa executable> mcp-server`; see
//! [`Engine::set_builtin_mcp`].

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempa_core::{ItemKind, Project, ThreadId};

use crate::engine::Engine;

/// The name agents see the server under.
pub const MCP_SERVER_NAME: &str = "tempa";
/// The argument that makes the desktop executable serve MCP.
pub const MCP_SERVER_ARG: &str = "mcp-server";
/// MCP protocol version answered when the client asks for one this server
/// does not know.
const PROTOCOL_VERSION: &str = "2025-06-18";
const KNOWN_VERSIONS: [&str; 3] = ["2024-11-05", "2025-03-26", "2025-06-18"];
/// Characters of chat text one `read_chat` call returns.
const READ_PAGE: usize = 20_000;

/// Serves MCP on `input`/`output` until `input` ends. `cwd` is the directory
/// the agent started the server in; it decides which project `list_chats`
/// means.
pub fn serve_mcp(
    engine: &Engine,
    cwd: &Path,
    input: impl BufRead,
    mut output: impl Write,
) -> std::io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            write_message(
                &mut output,
                &json!({"jsonrpc": "2.0", "id": null,
                        "error": {"code": -32700, "message": "parse error"}}),
            )?;
            continue;
        };
        if let Some(reply) = handle(engine, cwd, &message) {
            write_message(&mut output, &reply)?;
        }
    }
    Ok(())
}

fn write_message(output: &mut impl Write, message: &Value) -> std::io::Result<()> {
    writeln!(output, "{message}")?;
    output.flush()
}

/// The answer to one message, or `None` for notifications.
fn handle(engine: &Engine, cwd: &Path, message: &Value) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = asked
                .filter(|v| KNOWN_VERSIONS.contains(v))
                .unwrap_or(PROTOCOL_VERSION);
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": MCP_SERVER_NAME, "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Search and read the user's earlier Tempa chats, including \
                    chats with other coding agents and in other projects. Use it when the user \
                    refers to earlier work or a decision you don't see in this conversation.",
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match call_tool(engine, cwd, name, &args) {
                Ok(text) => json!({"content": [{"type": "text", "text": text}]}),
                Err(text) => {
                    json!({"content": [{"type": "text", "text": text}], "isError": true})
                }
            }
        }
        other => {
            return Some(json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": format!("method not found: {other}")}}));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn tools() -> Value {
    json!([
        {
            "name": "search_chats",
            "description": "Full-text search over every Tempa chat message (all projects, all agents). Returns matching excerpts with the chat id to pass to read_chat.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Words to look for; all must match."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 20, "description": "Most results, default 8."}
                },
                "required": ["query"]
            },
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "list_chats",
            "description": "The most recent Tempa chats of the project this agent works in (or of every project when it isn't one), with their ids.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50, "description": "Most chats, default 15."}
                }
            },
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "read_chat",
            "description": "The messages of one Tempa chat (user, assistant and plans), oldest first, in pages.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "chat_id": {"type": "string", "description": "An id from search_chats or list_chats."},
                    "offset": {"type": "integer", "minimum": 0, "description": "Character offset from the previous page's note, default 0."}
                },
                "required": ["chat_id"]
            },
            "annotations": {"readOnlyHint": true}
        }
    ])
}

fn call_tool(engine: &Engine, cwd: &Path, name: &str, args: &Value) -> Result<String, String> {
    let limit = |default: u64, max: u64| {
        args.get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(default)
            .clamp(1, max) as usize
    };
    match name {
        "search_chats" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if query.is_empty() {
                return Err("query is required".into());
            }
            search_chats(engine, query, limit(8, 20))
        }
        "list_chats" => list_chats(engine, cwd, limit(15, 50)),
        "read_chat" => {
            let id = args
                .get("chat_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if id.is_empty() {
                return Err("chat_id is required".into());
            }
            let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            read_chat(engine, &ThreadId::from(id.to_owned()), offset)
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

fn search_chats(engine: &Engine, query: &str, limit: usize) -> Result<String, String> {
    let hits = engine.search(query, limit).map_err(|e| e.to_string())?;
    if hits.is_empty() {
        return Ok(format!("No Tempa chat mentions \"{query}\"."));
    }
    let mut out = String::new();
    for hit in hits {
        let (title, project) = match engine.thread_view(&hit.item.thread_id) {
            Ok(view) => (view.thread.title, view.project.name),
            Err(_) => continue,
        };
        let snippet = hit.snippet.replace("<mark>", "").replace("</mark>", "");
        out.push_str(&format!(
            "- {title} [{project}] chat_id={} ({}): {}\n",
            hit.item.thread_id,
            speaker(hit.item.kind),
            snippet.trim()
        ));
    }
    if out.is_empty() {
        return Ok(format!("No Tempa chat mentions \"{query}\"."));
    }
    Ok(out)
}

fn list_chats(engine: &Engine, cwd: &Path, limit: usize) -> Result<String, String> {
    let projects = engine.projects().map_err(|e| e.to_string())?;
    let here = project_for(engine, &projects, cwd);
    let scope: Vec<&Project> = match &here {
        Some(project) => vec![project],
        None => projects.iter().collect(),
    };
    let mut chats = Vec::new();
    for project in scope {
        for thread in engine.threads(&project.id).map_err(|e| e.to_string())? {
            chats.push((thread, project.name.clone()));
        }
    }
    chats.sort_by_key(|chat| std::cmp::Reverse(chat.0.updated_at));
    chats.truncate(limit);
    if chats.is_empty() {
        return Ok("There are no Tempa chats yet.".into());
    }
    let mut out = match &here {
        Some(project) => format!("Recent chats in {}:\n", project.name),
        None => "Recent chats in every project:\n".to_string(),
    };
    for (thread, project) in chats {
        out.push_str(&format!(
            "- {} [{project}] chat_id={}\n",
            thread.title, thread.id
        ));
    }
    Ok(out)
}

/// The project whose checkout, or one of whose worktrees, holds `cwd`.
fn project_for(engine: &Engine, projects: &[Project], cwd: &Path) -> Option<Project> {
    let cwd = canonical(cwd);
    projects
        .iter()
        .find(|project| {
            if cwd.starts_with(canonical(Path::new(&project.root_path))) {
                return true;
            }
            engine.threads(&project.id).is_ok_and(|threads| {
                threads.iter().any(|thread| {
                    thread
                        .worktree_path
                        .as_deref()
                        .is_some_and(|wt| cwd.starts_with(canonical(Path::new(wt))))
                })
            })
        })
        .cloned()
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn read_chat(engine: &Engine, id: &ThreadId, offset: usize) -> Result<String, String> {
    let view = engine
        .thread_view(id)
        .map_err(|_| format!("No Tempa chat has the id {id}."))?;
    let mut text = format!("# {} [{}]\n\n", view.thread.title, view.project.name);
    for item in &view.items {
        if matches!(
            item.kind,
            ItemKind::UserMessage | ItemKind::AssistantMessage | ItemKind::ProposedPlan
        ) && !item.text.trim().is_empty()
        {
            text.push_str(&format!(
                "{}:\n{}\n\n",
                speaker(item.kind),
                item.text.trim()
            ));
        }
    }
    let chars: Vec<char> = text.chars().collect();
    if offset >= chars.len() {
        return Ok("(end of chat)".into());
    }
    let end = (offset + READ_PAGE).min(chars.len());
    let mut page: String = chars[offset..end].iter().collect();
    if end < chars.len() {
        page.push_str(&format!(
            "\n(more: call read_chat with chat_id={id} offset={end})"
        ));
    }
    Ok(page)
}

fn speaker(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::UserMessage => "User",
        ItemKind::AssistantMessage => "Assistant",
        ItemKind::ProposedPlan => "Plan",
        _ => "Note",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(engine: &Engine, cwd: &Path, messages: &[Value]) -> Vec<Value> {
        let input: String = messages.iter().map(|m| format!("{m}\n")).collect();
        let mut output = Vec::new();
        serve_mcp(engine, cwd, input.as_bytes(), &mut output).unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn handshake_and_tool_list() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let replies = call(
            &engine,
            tmp.path(),
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                       "params":{"protocolVersion":"2025-03-26","capabilities":{}}}),
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
                json!({"jsonrpc":"2.0","id":3,"method":"nope"}),
            ],
        );
        assert_eq!(replies.len(), 3, "notifications get no answer");
        assert_eq!(replies[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(replies[0]["result"]["serverInfo"]["name"], "tempa");
        let names: Vec<_> = replies[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["search_chats", "list_chats", "read_chat"]);
        assert_eq!(replies[2]["error"]["code"], -32601);
    }

    #[test]
    fn search_list_and_read_a_chat() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine
            .create_demo_project(&tmp.path().join("demo"))
            .unwrap();
        let thread = engine
            .create_thread(&project.id, "Parser bug", crate::Isolation::ProjectRoot)
            .unwrap();
        for (kind, text) in [
            (
                ItemKind::UserMessage,
                "why does the tokenizer drop unicode quotes",
            ),
            (
                ItemKind::AssistantMessage,
                "the tokenizer splits on bytes; fixed in lexer.rs",
            ),
        ] {
            engine
                .store()
                .insert_item(&tempa_core::Item {
                    id: tempa_core::ItemId::generate(),
                    thread_id: thread.id.clone(),
                    run_id: None,
                    run_ordinal: 0,
                    session_id: None,
                    kind,
                    text: text.into(),
                    detail: None,
                    status: tempa_core::ItemStatus::Completed,
                    run_status: None,
                    created_at: tempa_core::now_ms(),
                })
                .unwrap();
        }
        let replies = call(
            &engine,
            &tmp.path().join("demo"),
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                       "params":{"name":"search_chats","arguments":{"query":"tokenizer"}}}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
                       "params":{"name":"list_chats","arguments":{}}}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
                       "params":{"name":"read_chat","arguments":{"chat_id": thread.id.as_str()}}}),
            ],
        );
        let text = |ix: usize| {
            replies[ix]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert!(text(0).contains("Parser bug"), "{}", text(0));
        assert!(text(0).contains(&format!("chat_id={}", thread.id)));
        assert!(!text(0).contains("<mark>"));
        assert!(
            text(1).starts_with(&format!("Recent chats in {}", project.name)),
            "{}",
            text(1)
        );
        assert!(text(2).contains("User:\nwhy does the tokenizer"));
        assert!(text(2).contains("Assistant:\nthe tokenizer splits"));
    }

    #[test]
    fn errors_come_back_as_tool_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let replies = call(
            &engine,
            tmp.path(),
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                       "params":{"name":"read_chat","arguments":{"chat_id":"missing"}}}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
                       "params":{"name":"search_chats","arguments":{}}}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
                       "params":{"name":"list_chats","arguments":{}}}),
            ],
        );
        assert_eq!(replies[0]["result"]["isError"], true);
        assert_eq!(replies[1]["result"]["isError"], true);
        assert_eq!(
            replies[2]["result"]["content"][0]["text"],
            "There are no Tempa chats yet."
        );
    }
}
