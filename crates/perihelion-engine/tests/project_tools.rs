//! The project tools, as the app answers them for an agent.

mod common;

use std::sync::atomic::AtomicBool;

use common::Fixture;
use perihelion_core::Thread;
use perihelion_engine::{AgentCatalog, AgentEffect, Isolation, RuntimeMode};
use serde_json::{Value, json};

struct Setup {
    fx: Fixture,
    chat: Thread,
}

impl Setup {
    /// A full-access chat whose turn is running.
    fn new() -> Self {
        let fx = Fixture::new();
        let mut settings = fx.engine.settings().unwrap();
        settings.agents_manage_chats = true;
        fx.engine.save_settings(&settings).unwrap();
        let chat = fx.thread("Parent", Isolation::ProjectRoot);
        fx.engine
            .set_chat_runtime_mode(&chat.id, RuntimeMode::FullAccess)
            .unwrap();
        fx.engine.begin_turn(&chat.id, &fx.a, "go", false).unwrap();
        Self { fx, chat }
    }

    fn call(&self, tool: &str, args: Value) -> Result<(Value, Vec<AgentEffect>), String> {
        let catalog = AgentCatalog {
            agents: Vec::new(),
            caller_options: Vec::new(),
            target_pick: None,
        };
        self.fx
            .engine
            .agent_tool(&self.chat.id, tool, &args, &catalog)
            .map(|answer| (answer.reply, answer.effects))
    }

    fn create(&self, args: Value) -> String {
        let (reply, _) = self.call("project_create", args).unwrap();
        reply["projectId"].as_str().unwrap().to_owned()
    }
}

#[test]
fn a_project_is_added_changed_and_removed_but_its_folder_stays() {
    let s = Setup::new();
    let folder = s.fx._tmp.path().join("other");
    let args =
        json!({"title": "Other", "workspaceRoot": folder, "createWorkspaceRootIfMissing": true});
    let id = s.create(args.clone());
    let twice = s.call("project_create", args).unwrap_err();
    assert!(twice.contains("already uses"), "{twice}");
    let (listed, _) = s.call("project_list", json!({"limit": 1})).unwrap();
    assert_eq!(listed["nextCursor"], 1);

    let change = json!({"projectId": id, "title": "Renamed", "pinned": true, "autoPull": true,
        "defaultThreadEnvMode": "local", "projectIcon": {"kind": "monogram", "text": "ab"}});
    let (reply, _) = s.call("project_update", change).unwrap();
    assert_eq!(reply["title"], "Renamed");
    assert_eq!(reply["pinned"], true);
    assert_eq!(reply["autoPull"], true);
    assert_eq!(reply["defaultThreadEnvMode"], "local");
    assert_eq!(reply["projectIcon"]["text"], "ab");
    // A bad value changes nothing.
    let bad = json!({"projectId": id, "title": "No", "defaultThreadEnvMode": "cloud"});
    assert!(s.call("project_update", bad).is_err());
    let (read, _) = s.call("project_read", json!({"projectId": id})).unwrap();
    assert_eq!(read["title"], "Renamed");

    let (_, effects) = s.call("project_delete", json!({"projectId": id})).unwrap();
    assert!(matches!(
        effects[..],
        [AgentEffect::RemoveProject(_), AgentEffect::Notice(_)]
    ));
    let own = s.call(
        "project_delete",
        json!({"projectId": s.fx.project.id.as_str()}),
    );
    assert!(own.unwrap_err().contains("This chat is in that project"));
    assert!(folder.is_dir());
}

#[test]
fn a_project_with_chats_needs_force() {
    let s = Setup::new();
    let folder = s.fx._tmp.path().join("busy");
    let id = s.create(
        json!({"title": "Busy", "workspaceRoot": folder, "createWorkspaceRootIfMissing": true}),
    );
    let project = s.fx.engine.projects().unwrap();
    let project = project.iter().find(|p| p.id.as_str() == id).unwrap();
    s.fx.engine
        .create_thread(&project.id, "Chat", Isolation::ProjectRoot)
        .unwrap();
    let refused = s.call("project_delete", json!({"projectId": id}));
    assert!(refused.unwrap_err().contains("is not empty"));
    assert!(
        s.call("project_delete", json!({"projectId": id, "force": true}))
            .is_ok()
    );
}

#[test]
fn only_a_full_access_chat_that_does_not_plan_changes_projects() {
    let s = Setup::new();
    s.fx.engine
        .set_chat_runtime_mode(&s.chat.id, RuntimeMode::Auto)
        .unwrap();
    for (tool, args) in [
        ("project_create", json!({"title": "New"})),
        (
            "project_update",
            json!({"projectId": s.fx.project.id.as_str(), "title": "x"}),
        ),
        (
            "project_delete",
            json!({"projectId": s.fx.project.id.as_str()}),
        ),
    ] {
        let refused = s.call(tool, args).unwrap_err();
        assert!(refused.contains("full-access"), "{tool}: {refused}");
    }
    let clone = s.fx.engine.clone_for_agent(
        &s.chat.id,
        &json!({"remoteUrl": "/x", "destinationPath": "/y"}),
        &AtomicBool::new(false),
    );
    assert!(clone.unwrap_err().contains("full-access"));
    // Reading needs no more than the switch.
    assert!(s.call("project_list", json!({})).is_ok());
}

#[test]
fn a_clone_takes_no_secret_in_its_address_and_adds_no_project() {
    let s = Setup::new();
    let clone = |url: &str, to: &std::path::Path| {
        s.fx.engine.clone_for_agent(
            &s.chat.id,
            &json!({"remoteUrl": url, "destinationPath": to}),
            &AtomicBool::new(false),
        )
    };
    let to = s.fx._tmp.path().join("copy");
    for url in [
        "https://me:t0ken@host.invalid/o/r",
        "https://t0ken@host.invalid/o/r",
    ] {
        let refused = clone(url, &to).unwrap_err();
        assert!(refused.contains("password or token"), "{refused}");
        assert!(!refused.contains("t0ken"));
    }
    assert!(clone("ext::sh -c id", &to).is_err());
    let before = s.fx.engine.projects().unwrap().len();
    // A repository on this machine: no network.
    let done = clone(&s.fx.project_dir.to_string_lossy(), &to).unwrap();
    assert!(to.join(".git").is_dir());
    assert_eq!(done["cwd"], to.to_string_lossy().as_ref());
    assert_eq!(s.fx.engine.projects().unwrap().len(), before);
}

#[test]
fn an_agent_adds_an_mcp_server_and_its_secret_shows_only_as_stored() {
    let s = Setup::new();
    let file = s.fx.engine.write_secret_file("k3y").unwrap();
    let server = json!({"command": "docs-server", "args": ["--stdio"],
        "env": {"KEY": {"secretFile": file}, "MODE": "fast"}});
    let (reply, effects) = s
        .call(
            "mcp_server_update",
            json!({"name": "docs", "server": server}),
        )
        .unwrap();
    assert_eq!(
        reply["servers"]["docs"]["env"]["KEY"],
        json!({"stored": true})
    );
    assert_eq!(reply["servers"]["docs"]["env"]["MODE"], "fast");
    assert!(!reply.to_string().contains("k3y"));
    let told = matches!(&effects[0], AgentEffect::Notice(said) if said.contains("docs-server"));
    assert!(told, "{effects:?}");
    // Good for one save, and only a file of request_secret is read.
    assert!(!file.exists());
    let other = s.fx._tmp.path().join("other");
    std::fs::write(&other, "x").unwrap();
    let server = json!({"command": "docs-server", "env": {"KEY": {"secretFile": other}}});
    let refused = s.call(
        "mcp_server_update",
        json!({"name": "docs", "server": server}),
    );
    assert!(refused.unwrap_err().contains("request_secret"));
    // The stored one is kept, but not for another command.
    let keep = json!({"KEY": {"stored": true}});
    let same = json!({"command": "docs-server", "args": ["--stdio"], "env": keep});
    s.call("mcp_server_update", json!({"name": "docs", "server": same}))
        .unwrap();
    let moved = json!({"command": "another", "env": keep});
    assert!(
        s.call(
            "mcp_server_update",
            json!({"name": "docs", "server": moved})
        )
        .is_err()
    );
    let project = s.fx.project.id.as_str();
    let off = json!({"projectId": project, "name": "docs", "server": {"enabled": false}});
    let (reply, _) = s.call("mcp_server_update", off).unwrap();
    assert_eq!(reply["servers"]["docs"], json!({"enabled": false}));
    s.call("mcp_server_update", json!({"name": "docs", "server": null}))
        .unwrap();
    let (reply, _) = s.call("mcp_servers_read", json!({})).unwrap();
    assert_eq!(reply["servers"], json!({}));
    s.fx.engine
        .set_chat_runtime_mode(&s.chat.id, RuntimeMode::Auto)
        .unwrap();
    let server = json!({"name": "docs", "server": {"command": "x"}});
    assert!(
        s.call("mcp_server_update", server)
            .unwrap_err()
            .contains("full-access")
    );
}
