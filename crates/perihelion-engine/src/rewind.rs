//! Rewinding a thread to before one of the user's messages.

use std::path::Path;

use perihelion_core::{ItemId, ItemKind, RunStatus, Thread, ThreadId, ThreadStatus, now_ms};
use perihelion_git::Checkpoint;

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::repos::{is_own_worktree, unlinked_worktrees};

/// The result of [`Engine::rewind_thread`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rewind {
    /// The text of the message rewound to, as it was sent, ready to edit.
    pub text: String,
    /// Runs taken out of the thread, the message's own run included.
    pub runs_removed: usize,
    /// Whether the work tree went back to how it was before the message.
    pub files_restored: bool,
    /// Repositories of a multi-repo chat that had no snapshot to go back to, or
    /// that the chat has no worktree of, so they keep their changes.
    pub left_alone: Vec<String>,
    /// Repositories whose restore failed, with why: they may be partly back.
    pub failed: Vec<(String, String)>,
}

/// The label of the checkpoint taken before run `ordinal` of `thread_id`.
pub(crate) fn run_checkpoint_label(thread_id: &ThreadId, ordinal: u32) -> String {
    format!("run-{ordinal} {thread_id}")
}

/// Whether `label` is one of `thread_id`'s run checkpoints.
pub(crate) fn is_thread_checkpoint(label: &str, thread_id: &ThreadId) -> bool {
    label.starts_with("run-") && label.ends_with(&format!(" {thread_id}"))
}

/// Run checkpoints kept per chat; a rewind further back restores no files.
pub(crate) const CHECKPOINTS_PER_THREAD: usize = 50;
/// Checkpoints kept per repository across all chats, as a bound on growth.
pub(crate) const CHECKPOINTS_PER_REPO: usize = 1000;

/// Snapshots `dir` before run `ordinal` of `thread_id`.
fn checkpoint(dir: &Path, thread_id: &ThreadId, ordinal: u32) -> Option<String> {
    let label = run_checkpoint_label(thread_id, ordinal);
    if let Err(error) = perihelion_git::create_checkpoint(dir, &label) {
        return Some(format!("could not create checkpoint {label}: {error}"));
    }
    // Checkpoint refs are shared by every worktree of the repository, so
    // prune only this chat's own ones.
    let _ = perihelion_git::prune_checkpoints_where(dir, CHECKPOINTS_PER_THREAD, |c| {
        is_thread_checkpoint(&c.label, thread_id)
    });
    let _ = perihelion_git::prune_old_checkpoints(dir, CHECKPOINTS_PER_REPO);
    None
}

/// The newest snapshot `label` taken in `dir`. One that names no folder counts
/// only with `unmoved`.
pub(crate) fn find_checkpoint(
    dir: &Path,
    label: &str,
    unmoved: bool,
) -> Result<Option<Checkpoint>> {
    Ok(perihelion_git::list_checkpoints(dir)
        .map_err(|error| Error::Invalid(format!("could not read checkpoints: {error}")))?
        .into_iter()
        // One taken in another folder would overwrite this one with it.
        .filter(|c| c.label == label && c.taken_in(dir).unwrap_or(unmoved))
        .max_by_key(|c| c.created_at_ms))
}

/// Puts `dir` back to its snapshot `label`; `false` when it has none.
fn restore(dir: &Path, label: &str, unmoved: bool) -> Result<bool> {
    let Some(found) = find_checkpoint(dir, label, unmoved)? else {
        return Ok(false);
    };
    perihelion_git::restore_checkpoint(dir, &found.id).map_err(|error| {
        Error::Invalid(format!(
            "could not restore the files, and some may already be back: {error}"
        ))
    })?;
    Ok(true)
}

impl Engine {
    /// Snapshots the chat's folder and every other repository it works in,
    /// before run `ordinal`. Returns what could not be snapshotted.
    pub(crate) fn checkpoint_turn(
        &self,
        thread: &Thread,
        workdir: &Path,
        ordinal: u32,
    ) -> Vec<String> {
        let mut dirs: Vec<_> = match self.thread_repos(thread) {
            Ok(repos) => repos.into_iter().map(|repo| repo.path).collect(),
            Err(error) => {
                log::warn!("couldn't read the chat's repositories: {error}");
                Vec::new()
            }
        };
        if self.is_repo(thread) {
            dirs.push(workdir.to_path_buf());
        }
        // At once: a project can hold many repositories.
        std::thread::scope(|scope| {
            let all: Vec<_> = dirs
                .iter()
                .map(|dir| scope.spawn(move || checkpoint(dir, &thread.id, ordinal)))
                .collect();
            all.into_iter()
                .filter_map(|one| one.join().unwrap_or_default())
                .collect()
        })
    }

    /// Drops the chat's snapshots in its other repositories.
    pub(crate) fn forget_repo_checkpoints(&self, thread: &Thread) {
        for repo in self.thread_repos(thread).unwrap_or_default() {
            let _ = perihelion_git::prune_checkpoints_where(&repo.path, 0, |c| {
                is_thread_checkpoint(&c.label, &thread.id)
            });
        }
    }

    /// Takes the thread back to just before the user's message `item_id`:
    /// that message's run and every later run are marked rolled back, so they
    /// leave the transcript and no agent is told about them again. Every
    /// provider session of the thread forgets its native session, so the next
    /// turn starts a fresh one and hands over what is left.
    ///
    /// With `restore_files` the work tree also goes back to the checkpoint
    /// taken before that message, and so does every other repository the chat
    /// has a worktree of its own in; [`Rewind::left_alone`] names those that
    /// stay as they are and [`Rewind::failed`] those where it went wrong.
    ///
    /// Fails when the thread is busy or the item is not one of its user
    /// messages, and with `restore_files` when
    /// [`Engine::file_rewind_blocker`] names a reason. Nothing changes then.
    pub fn rewind_thread(
        &self,
        thread_id: &ThreadId,
        item_id: &ItemId,
        restore_files: bool,
    ) -> Result<Rewind> {
        self.refuse_subagent(thread_id)?;
        let _use = self.use_thread_folder(thread_id)?;
        let store = &self.inner.store;
        let thread = self.thread_of(thread_id)?;
        if matches!(
            thread.status,
            ThreadStatus::Running | ThreadStatus::NeedsApproval
        ) {
            return Err(Error::Invalid(format!(
                "thread {} is busy; stop the agent before rewinding",
                thread.id
            )));
        }
        let item = store
            .get_item(item_id)?
            .filter(|item| item.thread_id == thread.id && item.kind == ItemKind::UserMessage)
            .ok_or_else(|| Error::not_found("message", item_id))?;
        if item.run_id.is_none() || item.run_status == Some(RunStatus::RolledBack) {
            return Err(Error::Invalid(
                "only a message sent in this thread can be rewound to".to_owned(),
            ));
        }
        let ordinal = item.run_ordinal;

        // Files first: when the restore fails, nothing else has changed.
        let mut files_restored = false;
        let mut left_alone = Vec::new();
        let mut failed = Vec::new();
        if restore_files {
            // Asked again: the folder may have changed since the dialog opened.
            if let Some(why) = self.file_rewind_blocker(thread_id, item_id)? {
                return Err(Error::Invalid(why.to_owned()));
            }
            let label = run_checkpoint_label(&thread.id, ordinal);
            let unmoved = self.keeps_its_folder(&thread)?;
            files_restored = restore(&self.workdir(&thread)?, &label, unmoved)?;
            // One that fails is named with why; the rest go on.
            let repos = self.thread_repos(&thread)?;
            left_alone.extend(unlinked_worktrees(&thread, &repos));
            for repo in repos {
                // A checkout that is not the chat's own holds the user's work.
                if !is_own_worktree(&thread, &repo) {
                    left_alone.push(repo.name);
                    continue;
                }
                let done = self
                    .use_folder(&repo.path)
                    .and_then(|_use| restore(&repo.path, &label, false));
                match done {
                    Ok(true) => files_restored = true,
                    Ok(false) => left_alone.push(repo.name),
                    Err(error) => {
                        log::warn!("couldn't rewind {}: {error}", repo.name);
                        failed.push((repo.name, error.to_string()));
                    }
                }
            }
        }

        self.drop_rewound_answer_files(&thread.id, ordinal)?;
        let now = now_ms();
        let mut runs_removed = 0;
        for run in store.list_runs(&thread.id)? {
            if run.ordinal >= ordinal && run.status != RunStatus::RolledBack {
                store.finish_run(
                    &run.id,
                    RunStatus::RolledBack,
                    run.finished_at.unwrap_or(now),
                )?;
                runs_removed += 1;
            }
        }
        for mut session in store.list_sessions(&thread.id)? {
            session.drop_native();
            session.last_completed_run_ordinal = session
                .last_completed_run_ordinal
                .min(ordinal.saturating_sub(1));
            store.upsert_session(&session)?;
        }
        Ok(Rewind {
            text: item.text,
            runs_removed,
            files_restored,
            left_alone,
            failed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Engine, Isolation};

    #[test]
    fn every_repository_with_a_snapshot_goes_back() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = |name: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            perihelion_git::init_repository(&dir).unwrap();
            std::fs::write(dir.join("a.txt"), "before").unwrap();
            dir
        };
        let (app, api) = (repo("app"), repo("api"));
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine.add_project(&app).unwrap();
        engine.link_repo(&project.id, &api).unwrap();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap();
        let workdir = engine.workdir(&thread).unwrap();
        assert!(engine.checkpoint_turn(&thread, &workdir, 1).is_empty());
        // Added after the turn started: it has no snapshot from before it.
        let web = repo("web");
        engine.link_repo(&project.id, &web).unwrap();
        for dir in [&app, &api, &web] {
            std::fs::write(dir.join("a.txt"), "after").unwrap();
        }
        let label = run_checkpoint_label(&thread.id, 1);
        for dir in [&app, &api] {
            assert!(restore(dir, &label, false).unwrap());
            std::fs::write(dir.join("a.txt"), "after").unwrap();
        }
        assert!(!restore(&web, &label, false).unwrap());
        engine.forget_repo_checkpoints(&thread);
        assert!(!restore(&api, &label, false).unwrap());
    }

    #[test]
    fn a_later_turn_does_not_stand_in_for_the_one_that_ended() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(init.success());
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let checkpoint = |ordinal| {
            perihelion_git::create_checkpoint(repo.path(), &run_checkpoint_label(&thread, ordinal))
                .unwrap();
        };
        checkpoint(1);
        std::fs::write(repo.path().join("a.txt"), "turn one").unwrap();
        // The next turn started before anyone asked about the first.
        checkpoint(2);
        assert!(engine.last_turn_changed(&thread, 1).unwrap());
        assert!(!engine.last_turn_changed(&thread, 2).unwrap());
    }
}
