//! The commands of the `perihelion` terminal command that need no window: the
//! running app answers them from its own data. Their input is untrusted: a
//! folder is added only by `project add` or `app`, a chat is named by its id,
//! and a message goes through the queue the app runs turns from.

use std::path::Path;

use perihelion_core::{ItemKind, Project, Thread, ThreadId, ThreadStatus};
use serde_json::{Value, json};

use crate::agent_requests::{ChatProgress, RequestExtras};
use crate::app_socket::AppCommand;
use crate::delegation::AgentCatalog;
use crate::engine::Engine;
use crate::mcp_server::project_for;
use crate::outside_agents::OutsideStep;
use crate::threads::Isolation;

/// Characters of a new chat's title that is made from its first message.
const TITLE_CHARS: usize = 60;

type Answer = Result<Value, String>;

/// What `perihelion thread start` asked for.
struct NewChat<'a> {
    path: &'a Path,
    prompt: &'a str,
    title: Option<&'a str>,
    provider: Option<&'a str>,
    model: Option<&'a str>,
    worktree: bool,
    base: Option<&'a str>,
    options: &'a [(String, String)],
}

impl Engine {
    /// Runs `command` if it needs no window; `None` leaves it to the window.
    pub fn run_app_command(&self, command: &AppCommand) -> Option<Answer> {
        Some(match command {
            AppCommand::Activate
            | AppCommand::Open { .. }
            | AppCommand::App { .. }
            | AppCommand::ThreadSettle { .. }
            | AppCommand::ThreadUnsettle { .. }
            | AppCommand::ThreadConfigure { .. } => return None,
            // The window knows what options the agent has.
            AppCommand::ThreadStart { options, .. } if !options.is_empty() => return None,
            AppCommand::Policy => Ok(self.loaded_policy()),
            AppCommand::ProjectAdd { path } => self
                .add_named_folder(path)
                .map(|project| json!({"id": project.id.to_string(), "path": project.root_path})),
            AppCommand::ThreadStart { .. } => self.start_command(command),
            AppCommand::ThreadSend { id, prompt, fresh } => {
                // A question only the window can answer.
                let asks = self.named_thread(id).is_ok_and(|chat| {
                    self.waiting_questions(&chat.id)
                        .is_ok_and(|q| !q.is_empty())
                });
                if asks {
                    return None;
                }
                self.send_named_thread(id, prompt, *fresh)
            }
            AppCommand::ThreadShow { id } => self.show_named_thread(id),
            AppCommand::ThreadList => self.list_named_threads(),
            AppCommand::ThreadStatus { id } => self.status_of(id),
            AppCommand::McpTools { token } => self.outside_tools(token.as_str()),
            AppCommand::Mcp { token, tool, args } => {
                match self.outside_step(token.as_str(), tool, args, false) {
                    OutsideStep::Answer(answer) => answer,
                    // A dialog, or a turn to stop: both are the window's.
                    OutsideStep::Ask { .. } | OutsideStep::Stop(_) => return None,
                }
            }
        })
    }

    fn start_command(&self, command: &AppCommand) -> Answer {
        let AppCommand::ThreadStart {
            path,
            prompt,
            title,
            provider,
            model,
            worktree,
            base,
            options,
        } = command
        else {
            return Err("That is not a chat to start.".into());
        };
        self.start_named_thread(NewChat {
            path,
            prompt,
            title: title.as_deref(),
            provider: provider.as_deref(),
            model: model.as_deref(),
            worktree: *worktree,
            base: base.as_deref(),
            options,
        })
    }

    /// `perihelion thread start` with `--option`: started only when the policy and
    /// the agent in `catalog` take each of them.
    ///
    /// # Errors
    /// Why the chat can't be started so.
    pub fn start_with_options(&self, command: &AppCommand, catalog: &AgentCatalog) -> Answer {
        let AppCommand::ThreadStart {
            provider: Some(provider),
            options,
            ..
        } = command
        else {
            return Err("--option needs --provider and --model.".into());
        };
        let agent = catalog
            .find(provider)
            .or_else(|| catalog.find(&provider.to_ascii_lowercase()))
            .ok_or_else(|| format!("Provider {provider} is not available."))?;
        self.check_options(None, agent, options, &[])?;
        self.start_command(command)
    }

    /// Queues a message the user sent from a terminal; `fresh` starts a new
    /// agent session for it.
    ///
    /// # Errors
    /// When there is no such chat or it takes no message.
    pub fn send_named_thread(&self, id: &str, prompt: &str, fresh: bool) -> Result<Value, String> {
        let thread = self.named_thread(id)?;
        let extras = RequestExtras {
            user: true,
            fresh,
            ..RequestExtras::default()
        };
        self.queue_request(&thread.id, prompt, None, None, extras)
            .map_err(|error| error.to_string())?;
        Ok(json!({"id": thread.id.to_string()}))
    }

    fn add_named_folder(&self, path: &Path) -> Result<Project, String> {
        if !path.is_absolute() {
            return Err("The folder must be a full path.".into());
        }
        self.add_project(path).map_err(|error| error.to_string())
    }

    fn named_thread(&self, id: &str) -> Result<Thread, String> {
        self.store()
            .get_thread(&ThreadId::from(id.to_owned()))
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("No chat has the id {id}."))
    }

    fn start_named_thread(&self, new: NewChat<'_>) -> Answer {
        let NewChat {
            path,
            prompt,
            title,
            provider,
            model,
            worktree,
            base,
            options,
        } = new;
        if prompt.trim().is_empty() {
            return Err("The message is empty.".into());
        }
        if let Some(provider) = provider
            && !self
                .workspace_agents()
                .iter()
                .any(|agent| agent.provider.eq_ignore_ascii_case(provider))
        {
            return Err(format!("No agent is called {provider}."));
        }
        let projects = self.projects().map_err(|error| error.to_string())?;
        let project = project_for(self, &projects, path).ok_or_else(|| {
            format!(
                "{} is not in a project. Add it with: perihelion project add",
                path.display()
            )
        })?;
        let first_line = prompt.trim().lines().next().unwrap_or("");
        let title = title
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or(first_line)
            .chars()
            .take(TITLE_CHARS)
            .collect::<String>();
        let isolation = if worktree {
            Isolation::Worktree
        } else {
            Isolation::ProjectRoot
        };
        let thread = match base {
            Some(base) => self.create_thread_at(&project.id, &title, base),
            None => self.create_thread(&project.id, &title, isolation),
        }
        .map_err(|error| error.to_string())?;
        let extras = RequestExtras {
            model: model.map(str::to_owned),
            options: options.to_vec(),
            user: true,
            ..RequestExtras::default()
        };
        self.queue_request(&thread.id, prompt, provider, None, extras)
            .map_err(|error| error.to_string())?;
        Ok(json!({"id": thread.id.to_string()}))
    }

    fn show_named_thread(&self, id: &str) -> Answer {
        let view = self
            .thread_view(&self.named_thread(id)?.id)
            .map_err(|error| error.to_string())?;
        let messages: Vec<Value> = view
            .items
            .iter()
            .filter_map(|item| {
                let role = match item.kind {
                    ItemKind::UserMessage => "user",
                    ItemKind::AssistantMessage => "assistant",
                    ItemKind::ProposedPlan => "plan",
                    _ => return None,
                };
                (!item.text.trim().is_empty()).then(|| json!({"role": role, "text": item.text}))
            })
            .collect();
        Ok(json!({
            "id": view.thread.id.to_string(),
            "title": view.thread.title,
            "project": view.project.name,
            "status": status_word(view.thread.status),
            "messages": messages,
        }))
    }

    fn list_named_threads(&self) -> Answer {
        let mut chats = Vec::new();
        for project in self.projects().map_err(|error| error.to_string())? {
            for thread in self.threads(&project.id).map_err(|e| e.to_string())? {
                chats.push((thread, project.name.clone()));
            }
        }
        chats.sort_by_key(|chat| std::cmp::Reverse(chat.0.updated_at));
        let chats: Vec<Value> = chats
            .into_iter()
            .map(|(thread, project)| {
                json!({
                    "id": thread.id.to_string(),
                    "title": thread.title,
                    "project": project,
                    "status": status_word(thread.status),
                })
            })
            .collect();
        Ok(json!(chats))
    }

    /// Where a chat stands since the latest message queued for it.
    fn status_of(&self, id: &str) -> Answer {
        let id = self.named_thread(id)?.id;
        let progress = self.chat_progress(&id).map_err(|error| error.to_string())?;
        let (state, text) = match progress {
            ChatProgress::Queued => ("queued", None),
            ChatProgress::Working => ("working", None),
            ChatProgress::NeedsApproval => ("needs-input", None),
            ChatProgress::Done { reply, failed } => (if failed { "failed" } else { "done" }, reply),
            ChatProgress::Refused(reason) => ("refused", Some(reason)),
        };
        Ok(json!({"id": id.to_string(), "state": state, "reply": text}))
    }
}

fn status_word(status: ThreadStatus) -> &'static str {
    match status {
        ThreadStatus::Running => "working",
        ThreadStatus::NeedsApproval => "needs input",
        ThreadStatus::Archived => "archived",
        ThreadStatus::Failed => "failed",
        _ => "idle",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_tools::AgentEffect;
    use crate::delegation::{AgentCatalog, AgentEntry};

    fn engine() -> (Engine, tempfile::TempDir, tempfile::TempDir) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        (Engine::in_memory(data.path()).unwrap(), data, folder)
    }

    fn run(engine: &Engine, command: AppCommand) -> Answer {
        engine.run_app_command(&command).expect("needs no window")
    }

    fn start(path: &Path, prompt: &str) -> AppCommand {
        AppCommand::ThreadStart {
            path: path.to_path_buf(),
            prompt: prompt.to_owned(),
            title: None,
            provider: None,
            model: None,
            worktree: false,
            base: None,
            options: Vec::new(),
        }
    }

    #[test]
    fn a_thread_starts_only_in_an_added_folder_and_waits_in_the_queue() {
        let (engine, _data, folder) = engine();
        assert!(run(&engine, start(folder.path(), "hi")).is_err());
        assert_eq!(engine.projects().unwrap().len(), 0, "nothing was added");

        let relative = AppCommand::ProjectAdd { path: ".".into() };
        assert!(run(&engine, relative).is_err());
        let add = AppCommand::ProjectAdd {
            path: folder.path().to_path_buf(),
        };
        run(&engine, add).unwrap();

        let started = run(&engine, start(folder.path(), "Fix it\nplease")).unwrap();
        let id = started["id"].as_str().unwrap().to_owned();
        let queued = engine.pending_agent_requests().unwrap();
        assert_eq!(queued.len(), 1);
        assert!(queued[0].user, "typed by the user, not by an agent");
        let listed = run(&engine, AppCommand::ThreadList).unwrap();
        assert_eq!(listed[0]["title"], "Fix it");
        let status = run(&engine, AppCommand::ThreadStatus { id }).unwrap();
        assert_eq!(status["state"], "queued");

        let unknown = AppCommand::ThreadShow { id: "nope".into() };
        assert!(run(&engine, unknown).is_err());
        assert_eq!(engine.run_app_command(&AppCommand::Activate), None);
    }

    #[test]
    fn a_new_worktree_starts_at_the_base_named_and_send_can_be_fresh() {
        let (engine, _data, folder) = engine();
        let root = folder.path();
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.email=a@b",
                    "-c",
                    "user.name=a",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(root)
                .output()
                .unwrap();
            assert!(done.status.success(), "{args:?}: {done:?}");
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&["tag", "v1"]);
        git(&["commit", "-q", "--allow-empty", "-m", "two"]);
        let add = AppCommand::ProjectAdd {
            path: root.to_path_buf(),
        };
        run(&engine, add).unwrap();
        let at = |base: &str| {
            let mut command = start(root, "hi");
            if let AppCommand::ThreadStart { base: named, .. } = &mut command {
                *named = Some(base.to_owned());
            }
            run(&engine, command)
        };
        let missing = at("no-such").unwrap_err();
        assert!(missing.contains("no-such"), "{missing}");
        assert!(run(&engine, AppCommand::ThreadList).unwrap() == json!([]));

        let id = at("v1").unwrap()["id"].as_str().unwrap().to_owned();
        let thread = engine.named_thread(&id).unwrap();
        let worktree = thread.worktree_path.expect("a worktree");
        assert_eq!(
            perihelion_git::commit_of(Path::new(&worktree), "HEAD").unwrap(),
            perihelion_git::commit_of(root, "v1").unwrap(),
        );

        engine.send_named_thread(&id, "again", true).unwrap();
        let queued = engine.pending_agent_requests().unwrap();
        assert!(queued.iter().any(|request| request.fresh && request.user));
    }

    #[test]
    fn a_chat_is_configured_by_the_rules_of_the_agents_tool() {
        let (engine, _data, folder) = engine();
        run(
            &engine,
            AppCommand::ProjectAdd {
                path: folder.path().to_path_buf(),
            },
        )
        .unwrap();
        let id = run(&engine, start(folder.path(), "hi")).unwrap();
        let chat = ThreadId::from(id["id"].as_str().unwrap().to_owned());
        let catalog = AgentCatalog {
            agents: vec![AgentEntry {
                id: "codex".into(),
                provider: "codex".into(),
                label: "Codex".into(),
                available: true,
                models: vec![("gpt".into(), "GPT".into())],
                options: Vec::new(),
            }],
            ..AgentCatalog::default()
        };
        let set = |instance: &str, model: &str| {
            let selection = json!({"instanceId": instance, "model": model,
                "options": [{"id": "effort", "value": "high"}]});
            engine.configure_named_chat(&chat, selection, &catalog)
        };
        assert!(set("nobody", "gpt").unwrap_err().contains("nobody"));
        assert!(set("codex", "other").unwrap_err().contains("other"));
        let done = set("codex", "gpt").unwrap();
        assert!(
            matches!(&done.effects[..], [AgentEffect::Configure { options, .. }]
            if options == &[("effort".to_owned(), "high".to_owned())])
        );
    }

    #[test]
    fn a_chat_never_set_keeps_its_provider_while_a_turn_runs() {
        let (engine, _data, folder) = engine();
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let session = perihelion_core::ProviderSession {
            id: perihelion_core::ProviderSessionId::generate(),
            thread_id: chat.clone(),
            account_id: None,
            provider: "codex".into(),
            model: "gpt".into(),
            native_session_id: None,
            last_completed_run_ordinal: 0,
            context_window: None,
            used_tokens: None,
            created_at: 1,
            cost_micros: None,
            native_cost_micros: None,
            cost_currency: None,
        };
        engine.store().upsert_session(&session).unwrap();
        engine
            .store()
            .insert_run(&perihelion_core::Run {
                id: perihelion_core::RunId::generate(),
                thread_id: chat.clone(),
                ordinal: 1,
                session_id: session.id,
                status: perihelion_core::RunStatus::Running,
                started_at: 1,
                finished_at: None,
            })
            .unwrap();
        let agent = |id: &str| AgentEntry {
            id: id.into(),
            provider: id.into(),
            label: id.into(),
            available: true,
            models: Vec::new(),
            options: Vec::new(),
        };
        let catalog = AgentCatalog {
            agents: vec![agent("codex"), agent("claude-code")],
            ..AgentCatalog::default()
        };
        let set = |instance: &str| {
            let selection = json!({"instanceId": instance, "model": "m"});
            engine.configure_named_chat(&chat, selection, &catalog)
        };
        let refused = set("claude-code").unwrap_err();
        assert!(refused.starts_with("A turn is running"), "{refused}");
        set("codex").unwrap();
    }

    #[test]
    fn a_terminal_cannot_set_an_agents_mode_past_the_policy() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let policy = data.path().join("policy.json");
        std::fs::write(
            &policy,
            r#"{"schemaVersion": 1, "organization": "Org",
                "limits": {"maxRuntimeMode": "approval-required"}}"#,
        )
        .unwrap();
        std::fs::set_permissions(&policy, std::fs::Permissions::from_mode(0o644)).unwrap();
        let owner = std::fs::metadata(&policy).unwrap().uid();
        engine.load_managed_policy(&policy, owner).unwrap();
        let option = |id: &str, category: &str| perihelion_acp::ConfigOption {
            id: id.into(),
            name: id.into(),
            category: Some(category.into()),
            current_value: String::new(),
            options: Vec::new(),
        };
        let catalog = AgentCatalog {
            agents: vec![crate::delegation::AgentEntry {
                id: "codex".into(),
                provider: "codex".into(),
                label: "Codex".into(),
                available: true,
                models: Vec::new(),
                options: vec![
                    option("mode", "mode"),
                    option("sandbox", "sandbox"),
                    option("effort", "thought_level"),
                    option("agent", "agent"),
                ],
            }],
            ..AgentCatalog::default()
        };
        let with = |id: &str, value: &str| {
            let mut command = start(folder.path(), "hi");
            if let AppCommand::ThreadStart {
                provider, options, ..
            } = &mut command
            {
                *provider = Some("Codex".into());
                *options = vec![(id.into(), value.into())];
            }
            command
        };
        run(
            &engine,
            AppCommand::ProjectAdd {
                path: folder.path().into(),
            },
        )
        .unwrap();
        // Not answered without the window, which knows the options.
        assert_eq!(engine.run_app_command(&with("mode", "bypass")), None);
        for (id, value) in [
            ("mode", "bypass"),
            ("sandbox", "danger-full-access"),
            ("agent", "yolo"),
        ] {
            let refused = engine.start_with_options(&with(id, value), &catalog);
            assert!(refused.is_err(), "{id}");
        }
        assert_eq!(run(&engine, AppCommand::ThreadList).unwrap(), json!([]));
        let refused = engine
            .start_with_options(&with("sandbox", "off"), &catalog)
            .unwrap_err();
        assert!(refused.contains("It takes: effort, agent."), "{refused}");
        engine
            .start_with_options(&with("effort", "high"), &catalog)
            .unwrap();
    }
}
