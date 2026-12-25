//! The commands of the `perihelion` terminal command that need no window: the
//! running app answers them from its own data. Their input is untrusted: a
//! folder is added only by `project add` or `app`, a chat is named by its id,
//! and a message goes through the queue the app runs turns from.

use std::path::Path;

use perihelion_core::{ItemKind, Project, Thread, ThreadId, ThreadStatus};
use serde_json::{Value, json};

use crate::agent_requests::ChatProgress;
use crate::app_socket::AppCommand;
use crate::engine::Engine;
use crate::mcp_server::project_for;
use crate::outside_agents::OutsideStep;
use crate::threads::Isolation;

/// Characters of a new chat's title that is made from its first message.
const TITLE_CHARS: usize = 60;

type Answer = Result<Value, String>;

impl Engine {
    /// Runs `command` if it needs no window; `None` leaves it to the window.
    pub fn run_app_command(&self, command: &AppCommand) -> Option<Answer> {
        Some(match command {
            AppCommand::Activate
            | AppCommand::Open { .. }
            | AppCommand::App { .. }
            | AppCommand::ThreadSettle { .. } => return None,
            AppCommand::ProjectAdd { path } => self
                .add_named_folder(path)
                .map(|project| json!({"id": project.id.to_string(), "path": project.root_path})),
            AppCommand::ThreadStart {
                path,
                prompt,
                title,
                provider,
                model,
                worktree,
            } => self.start_named_thread(
                path,
                prompt,
                title.as_deref(),
                provider.as_deref(),
                model.as_deref(),
                *worktree,
            ),
            AppCommand::ThreadSend { id, prompt } => self.named_thread(id).and_then(|thread| {
                self.request_user_turn(&thread.id, prompt, None, None)
                    .map_err(|error| error.to_string())?;
                Ok(json!({"id": thread.id.to_string()}))
            }),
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

    fn start_named_thread(
        &self,
        path: &Path,
        prompt: &str,
        title: Option<&str>,
        provider: Option<&str>,
        model: Option<&str>,
        worktree: bool,
    ) -> Answer {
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
        let thread = self
            .create_thread(&project.id, &title, isolation)
            .map_err(|error| error.to_string())?;
        self.request_user_turn(&thread.id, prompt, provider, model)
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
}
