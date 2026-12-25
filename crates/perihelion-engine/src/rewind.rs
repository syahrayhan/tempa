//! Rewinding a thread to before one of the user's messages.

use perihelion_core::{ItemId, ItemKind, RunStatus, ThreadId, ThreadStatus, now_ms};

use crate::engine::Engine;
use crate::error::{Error, Result};

/// The result of [`Engine::rewind_thread`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rewind {
    /// The text of the message rewound to, as it was sent, ready to edit.
    pub text: String,
    /// Runs taken out of the thread, the message's own run included.
    pub runs_removed: usize,
    /// Whether the work tree went back to how it was before the message.
    pub files_restored: bool,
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

impl Engine {
    /// Takes the thread back to just before the user's message `item_id`:
    /// that message's run and every later run are marked rolled back, so they
    /// leave the transcript and no agent is told about them again. Every
    /// provider session of the thread forgets its native session, so the next
    /// turn starts a fresh one and hands over what is left.
    ///
    /// With `restore_files` the work tree also goes back to the checkpoint
    /// taken before that message. When there is no such checkpoint (not a
    /// repository, an older or pruned one, or one of another folder) the chat is rewound anyway and
    /// [`Rewind::files_restored`] says so.
    ///
    /// Fails when the thread is busy or the item is not one of its user
    /// messages.
    pub fn rewind_thread(
        &self,
        thread_id: &ThreadId,
        item_id: &ItemId,
        restore_files: bool,
    ) -> Result<Rewind> {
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
        if restore_files && self.is_repo(&thread) {
            let workdir = self.workdir(&thread)?;
            let label = run_checkpoint_label(&thread.id, ordinal);
            let unmoved = store
                .get_setting(&crate::workspace_folder::moved_key(&thread.id))?
                .is_none();
            let checkpoint = perihelion_git::list_checkpoints(&workdir)
                .map_err(|error| Error::Invalid(format!("could not read checkpoints: {error}")))?
                .into_iter()
                // One taken in another folder would overwrite this one with it.
                .filter(|checkpoint| {
                    checkpoint.label == label && checkpoint.taken_in(&workdir).unwrap_or(unmoved)
                })
                .max_by_key(|checkpoint| checkpoint.created_at_ms);
            if let Some(checkpoint) = checkpoint {
                perihelion_git::restore_checkpoint(&workdir, &checkpoint.id).map_err(|error| {
                    Error::Invalid(format!("could not restore the files: {error}"))
                })?;
                files_restored = true;
            }
        }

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
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Engine, Isolation};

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
