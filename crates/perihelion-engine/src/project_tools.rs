//! The tools about projects, after T3 Code's: list and read them, add, clone,
//! change and remove. A project's folder is never deleted.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use perihelion_core::{Project, ProjectId, ThreadId, ThreadStatus};
use serde_json::{Value, json};

use crate::agent_tools::{AgentAnswer, AgentEffect};
use crate::engine::Engine;
use crate::project_meta::ProjectIcon;
use crate::projects::expand_home;
use crate::settings::RuntimeMode;
use crate::worktree_setup::ProjectConfig;

/// Longest a clone an agent asks for may take.
pub(crate) const CLONE_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

const NEEDS_FULL_ACCESS: &str = "Changing projects or environment settings needs a live \
    full-access calling chat that is not in plan mode.";

impl Engine {
    /// Why `caller` may not change projects or settings, as T3 Code.
    pub(crate) fn require_full_access(&self, caller: &ThreadId) -> Result<(), String> {
        if self.chat_runtime_mode(caller) == RuntimeMode::FullAccess
            && !self.chat_planning(caller)?
        {
            Ok(())
        } else {
            Err(NEEDS_FULL_ACCESS.into())
        }
    }

    pub(crate) fn project_tool(
        &self,
        caller: &ThreadId,
        tool: &str,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        match tool {
            "project_list" => self.list_projects_for_agent(args).map(AgentAnswer::said),
            "project_read" => {
                let project = self.named_project(args)?;
                self.project_for_agent(&project).map(AgentAnswer::said)
            }
            "project_create" => self.create_project_for_agent(caller, args),
            "project_update" => self.update_project_for_agent(caller, args),
            "project_delete" => self.delete_project_for_agent(caller, args),
            other => Err(format!("unknown tool: {other}")),
        }
    }

    fn named_project(&self, args: &Value) -> Result<Project, String> {
        let id = args["projectId"].as_str().unwrap_or("");
        if id.is_empty() {
            return Err("projectId is required.".into());
        }
        self.project_of(&ProjectId::from(id.to_owned()))
            .map_err(|_| format!("Project {id} was not found."))
    }

    fn list_projects_for_agent(&self, args: &Value) -> Result<Value, String> {
        let projects = self.projects().map_err(|e| e.to_string())?;
        let from = args["cursor"].as_u64().unwrap_or(0) as usize;
        let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 100) as usize;
        let rows: Vec<Value> = projects
            .iter()
            .skip(from)
            .take(limit)
            .map(|project| {
                json!({
                    "projectId": project.id.to_string(),
                    "title": project.name,
                    "workspaceRoot": project.root_path,
                })
            })
            .collect();
        let next = (from + rows.len() < projects.len()).then_some(from + rows.len());
        Ok(json!({"projects": rows, "nextCursor": next}))
    }

    fn project_for_agent(&self, project: &Project) -> Result<Value, String> {
        let meta = self.project_meta(&project.id).map_err(|e| e.to_string())?;
        let own = self
            .project_defaults(&project.id)
            .map_err(|e| e.to_string())?;
        let scripts = ProjectConfig::load(Path::new(&project.root_path))
            .map(|config| config.scripts)
            .unwrap_or_default();
        let icon = match meta.icon {
            Some(ProjectIcon::Emoji(emoji)) => json!({"kind": "emoji", "emoji": emoji}),
            Some(ProjectIcon::Monogram { letters, .. }) => {
                json!({"kind": "monogram", "text": letters})
            }
            Some(ProjectIcon::Image(_)) => json!({"kind": "image"}),
            None => Value::Null,
        };
        Ok(json!({
            "projectId": project.id.to_string(),
            "title": project.name,
            "workspaceRoot": project.root_path,
            "createdAt": project.created_at,
            "pinned": meta.pinned,
            "archived": meta.archived,
            "projectIcon": icon,
            "autoPull": own.auto_pull,
            "defaultThreadEnvMode": own.new_worktree.map(|new| if new { "worktree" } else { "local" }),
            // Of perihelion.json in the repository.
            "scripts": scripts,
        }))
    }

    fn create_project_for_agent(
        &self,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        self.require_full_access(caller)?;
        let title = args["title"].as_str().unwrap_or("").trim();
        if title.is_empty() {
            return Err("title is required.".into());
        }
        if !args["defaultModelSelection"].is_null() {
            return Err("Creating a project does not set its default model.".into());
        }
        let (project, commit_error) = match args["workspaceRoot"].as_str() {
            None => {
                let made = self
                    .create_new_project(title, None)
                    .map_err(|e| e.to_string())?;
                (made.project, made.warnings.join(" "))
            }
            Some(root) => {
                let root = expand_home(root);
                if !root.is_absolute() {
                    return Err("workspaceRoot must be an absolute path.".into());
                }
                if !root.exists() && args["createWorkspaceRootIfMissing"] == true {
                    std::fs::create_dir_all(&root)
                        .map_err(|e| format!("Couldn't create the folder: {e}"))?;
                }
                let real = root
                    .canonicalize()
                    .map_err(|e| format!("Couldn't open {}: {e}", root.display()))?;
                let real = real.to_string_lossy();
                let projects = self.projects().map_err(|e| e.to_string())?;
                if projects.iter().any(|project| project.root_path == *real) {
                    return Err(format!("A project already uses the folder {real}."));
                }
                let project = self.add_project(&root).map_err(|e| e.to_string())?;
                self.rename_project(&project.id, title)
                    .map_err(|e| e.to_string())?;
                (project, String::new())
            }
        };
        let project = self.project_of(&project.id).map_err(|e| e.to_string())?;
        let mut reply = self.project_for_agent(&project)?;
        if !commit_error.is_empty() {
            reply["commitError"] = json!(commit_error);
        }
        Ok(AgentAnswer::with(reply, vec![AgentEffect::Reload]))
    }

    fn update_project_for_agent(
        &self,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        self.require_full_access(caller)?;
        let project = self.named_project(args)?;
        let id = &project.id;
        let failed = |e: crate::Error| e.to_string();
        // Read before anything is changed, so a bad value changes nothing.
        let title = args["title"].as_str();
        let env = match args.get("defaultThreadEnvMode") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(mode) if mode == "local" => Some(Some(false)),
            Some(mode) if mode == "worktree" => Some(Some(true)),
            Some(_) => return Err("defaultThreadEnvMode is local, worktree or null.".into()),
        };
        let icon = match args.get("projectIcon") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(icon) => Some(Some(match icon["kind"].as_str() {
                Some("emoji") => {
                    ProjectIcon::Emoji(icon["emoji"].as_str().unwrap_or("").to_owned())
                }
                Some("monogram") => ProjectIcon::Monogram {
                    letters: icon["text"].as_str().unwrap_or("").to_owned(),
                    color: None,
                },
                _ => return Err("projectIcon is an emoji or a monogram, or null.".into()),
            })),
        };
        let auto_pull = args["autoPull"].as_bool();
        let locked = self.locked_overrides();
        for (asked, field) in [
            (auto_pull.is_some(), "auto_pull"),
            (env.is_some(), "new_worktree"),
        ] {
            if asked && locked.contains(&field) {
                return Err("A policy of this machine locks that setting.".into());
            }
        }
        if let Some(root) = args["workspaceRoot"].as_str() {
            if self.is_scratch_project(&project) {
                return Err("The folder of \"No project\" can't be changed.".into());
            }
            let root = expand_home(root);
            if !root.is_absolute() {
                return Err("workspaceRoot must be an absolute path.".into());
            }
            self.change_project_folder(id, &root).map_err(failed)?;
        }
        if let Some(title) = title {
            self.rename_project(id, title).map_err(failed)?;
        }
        if let Some(icon) = icon {
            self.set_project_icon(id, icon).map_err(failed)?;
        }
        if auto_pull.is_some() || env.is_some() {
            let mut own = self.project_defaults(id).map_err(failed)?;
            own.auto_pull = auto_pull.or(own.auto_pull);
            if let Some(env) = env {
                own.new_worktree = env;
            }
            self.save_project_defaults(id, &own).map_err(failed)?;
        }
        if let Some(pinned) = args["pinned"].as_bool() {
            self.set_project_pinned(id, pinned).map_err(failed)?;
        }
        if let Some(archived) = args["archived"].as_bool() {
            self.set_project_archived(id, archived).map_err(failed)?;
        }
        let project = self.project_of(id).map_err(failed)?;
        let reply = self.project_for_agent(&project)?;
        Ok(AgentAnswer::with(reply, vec![AgentEffect::Reload]))
    }

    /// Checked here; the app removes it, as it stops what runs for its chats.
    fn delete_project_for_agent(
        &self,
        caller: &ThreadId,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        self.require_full_access(caller)?;
        let project = self.named_project(args)?;
        if self.is_scratch_project(&project) {
            return Err(
                "\"No project\" is the built-in scratch project and cannot be \
                        deleted through MCP. The user can remove it in the sidebar."
                    .into(),
            );
        }
        let own = self.thread_view(caller).map_err(|e| e.to_string())?.project;
        if own.id == project.id {
            return Err("This chat is in that project, so it can't delete it.".into());
        }
        let failed = |e: crate::Error| e.to_string();
        let mut chats = self.threads(&project.id).map_err(failed)?;
        chats.extend(self.archived_threads(&project.id).map_err(failed)?);
        if !chats.is_empty() && args["force"] != true {
            return Err(format!("Project {} is not empty.", project.id));
        }
        if chats.iter().any(|chat| {
            matches!(
                chat.status,
                ThreadStatus::Running | ThreadStatus::NeedsApproval
            )
        }) {
            return Err("Stop the agents before removing this project.".into());
        }
        let reply = json!({"projectId": project.id.to_string(), "deleted": true});
        let said = format!(
            "An agent removed the project {} with {} from Perihelion. Its folder is still there.",
            crate::untrusted::label(&project.name, 80),
            match chats.len() {
                1 => "1 chat".to_owned(),
                count => format!("{count} chats"),
            }
        );
        // Said only once it is gone.
        Ok(AgentAnswer::with(
            reply,
            vec![
                AgentEffect::RemoveProject(project.id),
                AgentEffect::Notice(said),
            ],
        ))
    }

    /// `project_clone`: git clones into an empty or new folder with the user's
    /// own credentials; `cancel` stops it. Adding the project is a call of
    /// its own, as in T3 Code.
    pub fn clone_for_agent(
        &self,
        caller: &ThreadId,
        args: &Value,
        cancel: &AtomicBool,
    ) -> Result<Value, String> {
        self.check_agent_call(caller, "project_clone")?;
        self.require_full_access(caller)?;
        let url = args["remoteUrl"].as_str().unwrap_or("");
        let url = perihelion_git::parse_clone_url(url).map_err(|e| e.to_string())?;
        if has_password(&url) {
            return Err(
                "Don't put a password or token in remoteUrl: git uses the user's own \
                        credentials."
                    .into(),
            );
        }
        let destination = expand_home(args["destinationPath"].as_str().unwrap_or(""));
        if !destination.is_absolute() {
            return Err("destinationPath must be an absolute path.".into());
        }
        let origin = perihelion_git::clone_repository(&url, &destination, cancel, &mut |_| {})
            .map_err(|e| e.to_string())?;
        Ok(json!({
            "cwd": destination.to_string_lossy(),
            "remoteUrl": origin,
            "repository": null,
        }))
    }
}

/// Whether a web address carries a secret of its own.
fn has_password(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    authority.rsplit_once('@').is_some_and(|(user, _)| {
        // A lone user over http is as often a token.
        user.contains(':') || scheme.eq_ignore_ascii_case("https") || scheme == "http"
    })
}
