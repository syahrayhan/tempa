//! `worktree_status`, `worktree_list` and `worktree_handoff`, after T3 Code's.
//! A handoff makes the worktree while the turn runs and moves the chat there
//! once it has ended. Uncommitted changes stay where they are, as in T3.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use perihelion_core::{RunStatus, Thread, ThreadId, ThreadStatus, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agent_requests::RequestExtras;
use crate::agent_tools::AgentAnswer;
use crate::delegation::{ENDED, stop_lock};
use crate::engine::Engine;
use crate::settings::RuntimeMode;

/// Store key for a chat that moves to its new worktree at its turn's end.
const PREFIX: &str = "worktree_handoff:";

#[derive(Serialize, Deserialize)]
struct Handoff {
    run: String,
    path: PathBuf,
    branch: String,
    setup: bool,
    /// Stopped or cancelled since: the chat still moves, and does not carry on.
    #[serde(default)]
    stopped: bool,
}

/// A chat that just moved to its worktree.
#[derive(Debug)]
pub struct MovedChat {
    pub thread: Thread,
    /// Its setup script has to run there.
    pub run_setup: bool,
}

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Engine {
    pub(crate) fn worktree_tool(
        &self,
        caller: &ThreadId,
        tool: &str,
        args: &Value,
    ) -> Result<AgentAnswer, String> {
        match tool {
            "worktree_status" => {
                let view = self.thread_view(caller).map_err(error)?;
                Ok(AgentAnswer::said(json!({
                    "attached": view.thread.worktree_path.is_some(),
                    "worktreePath": view.thread.worktree_path,
                    "branch": view.thread.branch,
                    "projectWorkspaceRoot": view.project.root_path,
                    "defaultStartFromOrigin": self
                        .start_from_remote(&view.project.id)
                        .map_err(error)?,
                })))
            }
            "worktree_list" => self.list_refs(caller, args).map(AgentAnswer::said),
            "worktree_handoff" => self.hand_off(caller, args).map(AgentAnswer::said),
            other => Err(format!("unknown tool: {other}")),
        }
    }

    fn list_refs(&self, caller: &ThreadId, args: &Value) -> Result<Value, String> {
        let mut chat = caller.clone();
        if let Some(other) = args["chat_id"].as_str().filter(|id| *id != caller.as_str()) {
            if !self.settings().map_err(error)?.agents_manage_chats {
                return Err(
                    "Another chat's worktrees need the user to let agents manage chats.".into(),
                );
            }
            chat = ThreadId::from(other.to_owned());
        }
        let own = self.thread_view(caller).map_err(error)?.project.id;
        let view = self
            .thread_view(&chat)
            .ok()
            .filter(|view| view.project.id == own)
            .ok_or_else(|| format!("No Perihelion chat of this project has the id {chat}."))?;
        let dir = self.workdir(&view.thread).map_err(error)?;
        let repo = perihelion_git::Repo::discover(&dir).map_err(error)?;
        let checkouts = repo.list_worktrees().map_err(error)?;
        let query = args["query"].as_str().unwrap_or("").to_lowercase();
        let kind = args["refKind"].as_str().unwrap_or("all");
        let refs: Vec<Value> = perihelion_git::list_branches(&dir)
            .map_err(error)?
            .into_iter()
            .filter(|branch| branch.name.to_lowercase().contains(&query))
            .filter(|branch| match kind {
                "local" => !branch.is_remote,
                "remote" => branch.is_remote,
                _ => true,
            })
            .map(|branch| {
                let path = checkouts
                    .iter()
                    .find(|tree| tree.branch.as_deref() == Some(branch.name.as_str()))
                    .map(|tree| tree.path.display().to_string());
                json!({"name": branch.name, "isRemote": branch.is_remote, "worktreePath": path})
            })
            .collect();
        let cursor = args["cursor"].as_u64().unwrap_or(0) as usize;
        let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 200) as usize;
        let end = cursor.saturating_add(limit);
        let total = refs.len();
        let page: Vec<Value> = refs.into_iter().skip(cursor).take(limit).collect();
        Ok(json!({"refs": page, "nextCursor": (end < total).then_some(end), "totalCount": total}))
    }

    /// Whether `chat` waits to move to a worktree, so nothing new starts in it.
    pub fn worktree_handoff_pending(&self, chat: &ThreadId) -> bool {
        self.store()
            .get_setting(&format!("{PREFIX}{chat}"))
            .is_ok_and(|row| row.is_some())
    }

    fn hand_off(&self, caller: &ThreadId, args: &Value) -> Result<Value, String> {
        if let Some(refusal) = self.plan_refusal(Some(caller), None) {
            return Err(refusal);
        }
        let view = self.thread_view(caller).map_err(error)?;
        let (thread, project) = (view.thread, view.project);
        if thread.worktree_path.is_some() {
            return Err("This chat is already in a worktree.".into());
        }
        if self.worktree_handoff_pending(caller) {
            return Err("A worktree handoff is already in progress for this chat.".into());
        }
        let run = self.live_run(caller)?.ok_or(ENDED)?;
        if !self.can_have_worktree(&project).map_err(error)? {
            return Err("The project is not a Git repository with a commit.".into());
        }
        let root = Path::new(&project.root_path);
        let repo = perihelion_git::Repo::discover(root).map_err(error)?;
        let branch = args["branch"].as_str().map(str::trim).unwrap_or("");
        if branch.is_empty() || branch.starts_with('-') {
            return Err("branch is required.".into());
        }
        if perihelion_git::branch_exists(root, branch).map_err(error)? {
            return Err(format!(
                "Branch '{branch}' already exists. Choose a different branch name, or delete the \
                 existing branch first."
            ));
        }
        let base = match args["baseRef"].as_str().map(str::trim) {
            Some(base) if base.starts_with('-') => return Err("baseRef is not a ref.".into()),
            Some(base) => base.to_owned(),
            None => repo.current_branch().map_err(error)?.ok_or(
                "Could not determine the current branch of the project workspace (detached \
                 HEAD?). Pass baseRef explicitly.",
            )?,
        };
        let from_origin = args["startFromOrigin"]
            .as_bool()
            .map_or_else(|| self.start_from_remote(&project.id), Ok)
            .map_err(error)?;
        let mut start = if perihelion_git::branch_exists(root, &base).map_err(error)? {
            format!("refs/heads/{base}")
        } else {
            base.clone()
        };
        let mut started_from_origin = false;
        if from_origin {
            if let Err(error) = perihelion_git::fetch_origin(root) {
                log::warn!("couldn't fetch before starting from origin/{base}: {error}");
            }
            let remote = format!("origin/{base}");
            if perihelion_git::remote_branch_exists(root, &remote).map_err(error)? {
                start = format!("refs/remotes/{remote}");
                started_from_origin = true;
            }
        }
        let (dir, _) = self
            .worktree_place(&project, caller, branch)
            .map_err(error)?;
        let dir = self.laid_out_dir(&project, dir);
        let (path, _) = self
            .build_worktree(&project, caller, &repo, (&dir, branch), Some(&start), false)
            .map_err(error)?;
        // A project's own script never runs for a chat that has to ask first.
        let asked = args["runSetupScript"].as_bool().unwrap_or(true);
        let allowed = self.chat_runtime_mode(caller) == RuntimeMode::FullAccess;
        let handoff = Handoff {
            run: run.as_str().to_owned(),
            path: path.clone(),
            branch: branch.to_owned(),
            setup: asked && allowed,
            stopped: false,
        };
        let row = serde_json::to_string(&handoff).map_err(error)?;
        // Making the worktree took a while: Stop may have come since.
        let written = {
            let _stops = stop_lock();
            match self.live_run(caller)? {
                Some(live) if live == run => self
                    .store()
                    .set_setting(&format!("{PREFIX}{}", thread.id), &row)
                    .map_err(error),
                _ => Err(ENDED.to_owned()),
            }
        };
        if let Err(error) = written {
            self.remove_linked_worktrees(&project.id, &path);
            if let Err(error) = repo.discard_worktree(&path, Some(branch)) {
                log::warn!("kept worktree {}: {error}", path.display());
            }
            return Err(error);
        }
        // Nor does one of its actions.
        if asked || !allowed {
            self.note_new_worktree(&path.display().to_string(), !allowed)
                .map_err(error)?;
        }
        let setup = if handoff.setup {
            "scheduled"
        } else {
            "skipped"
        };
        let mut note = "Handoff recorded. End your turn now: the chat then moves to the worktree \
                        and continues there. Uncommitted changes stay in the old checkout."
            .to_owned();
        if asked && !allowed {
            note.push_str(" Project setup scripts do not run for a chat below Full access.");
        }
        Ok(json!({
            "worktreePath": path.display().to_string(),
            "branch": branch,
            "baseRef": base,
            "startedFromOrigin": started_from_origin,
            "setupScript": {"status": setup},
            "continuation": {"status": "scheduled"},
            "note": note,
        }))
    }

    /// Moves the chats whose turn has ended to the worktree made for them, and
    /// lets a turn that completed carry on there. One that could not move is
    /// tried again the next time.
    pub fn apply_worktree_handoffs(&self) -> Result<Vec<MovedChat>, String> {
        // One window moves them at a time.
        static MOVES: Mutex<()> = Mutex::new(());
        let _moves = MOVES.lock().unwrap_or_else(PoisonError::into_inner);
        let waiting = self.store().settings_with_prefix(PREFIX).map_err(error)?;
        let mut moved = Vec::new();
        for (key, row) in waiting {
            let chat = ThreadId::from(key[PREFIX.len()..].to_owned());
            match self.hand_over(&chat, &row) {
                Ok(Handed::Running) => continue,
                Ok(Handed::Moved(chat)) => moved.push(*chat),
                Ok(Handed::Dropped) => {}
                Err(error) => {
                    log::warn!("couldn't move {chat} to its worktree: {error}");
                    continue;
                }
            }
            // Only now: until then the chat counts as at work.
            if let Err(error) = self.store().delete_setting(&key) {
                log::warn!("couldn't forget the handoff of {chat}: {error}");
            }
        }
        Ok(moved)
    }

    /// The move of `chat`, when one waits, is followed by no message. Under the
    /// stop lock.
    pub(crate) fn stop_handoff_continuation(&self, chat: &ThreadId) -> crate::Result<()> {
        let key = format!("{PREFIX}{chat}");
        if let Some(row) = self.store().get_setting(&key)?
            && let Ok(mut handoff) = serde_json::from_str::<Handoff>(&row)
        {
            handoff.stopped = true;
            let row = serde_json::to_string(&handoff).unwrap_or(row);
            self.store().set_setting(&key, &row)?;
        }
        Ok(())
    }

    fn hand_over(&self, chat: &ThreadId, row: &str) -> Result<Handed, String> {
        let latest = self.store().latest_run(chat).map_err(error)?;
        if latest.as_ref().is_some_and(|run| run.finished_at.is_none()) {
            return Ok(Handed::Running);
        }
        let Ok(handoff) = serde_json::from_str::<Handoff>(row) else {
            return Ok(Handed::Dropped);
        };
        // A chat deleted or archived meanwhile stays; so does the folder.
        let Some(thread) = self.store().get_thread(chat).map_err(error)? else {
            return Ok(Handed::Dropped);
        };
        let path = handoff.path.display().to_string();
        let elsewhere = thread.worktree_path.as_ref().is_some_and(|at| *at != path);
        if thread.status == ThreadStatus::Archived || elsewhere {
            return Ok(Handed::Dropped);
        }
        self.leave_folder(&thread).map_err(error)?;
        let thread = self
            .store()
            .modify_thread(chat, |thread| {
                thread.worktree_path = Some(path.clone());
                thread.branch = Some(handoff.branch.clone());
                thread.updated_at = now_ms();
            })
            .map_err(error)?;
        let asked = self.latest_asked_run(chat).map_err(error)?;
        let completed = asked.is_some_and(|run| {
            run.id.to_string() == handoff.run && run.status == RunStatus::Completed
        });
        // Read again with stops held off: one may have come since.
        let _stops = stop_lock();
        let stopped = self
            .store()
            .get_setting(&format!("{PREFIX}{chat}"))
            .map_err(error)?
            .and_then(|row| serde_json::from_str::<Handoff>(&row).ok())
            .is_some_and(|handoff| handoff.stopped);
        if completed && !stopped {
            let text = format!(
                "This chat now works in the worktree {path} on the branch {}. Continue the task \
                 there.",
                handoff.branch
            );
            // It touches only this chat, so it runs with agents' chats
            // turned off too; Stop still drops it.
            let extras = RequestExtras {
                user: true,
                wake: true,
                ..RequestExtras::default()
            };
            self.queue_request(chat, &text, None, Some(chat), extras)
                .map_err(error)?;
        }
        Ok(Handed::Moved(Box::new(MovedChat {
            thread,
            run_setup: handoff.setup,
        })))
    }
}

/// What became of one waiting handoff.
enum Handed {
    Running,
    Moved(Box<MovedChat>),
    Dropped,
}
