//! The commit bar's "Generate": a commit message written from the changes.

use super::*;

impl ReviewView {
    /// What writes commit messages here; `None` hides "Generate".
    pub(crate) fn set_writer(
        &mut self,
        writer: Option<Writer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let placeholder = if writer.is_some() {
            "Leave empty to auto-generate"
        } else {
            "Commit message"
        };
        self.commit_message.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx)
        });
        self.writer = writer;
        cx.notify();
    }

    /// Writes a message into the box, asking first when it holds one; stops the
    /// writing when it already runs.
    pub(super) fn generate_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stop_generating() {
            cx.notify();
        } else if !self.has_commit_message(cx) {
            self.write_message(window, cx);
        } else {
            let owner = cx.entity().downgrade();
            confirm_replace(
                "Replace your commit message?",
                window,
                cx,
                move |window, cx| {
                    let _ = owner.update(cx, |this, cx| this.write_message(window, cx));
                },
            );
        }
    }

    /// Whether there was a message being written, now cancelled.
    pub(super) fn stop_generating(&mut self) -> bool {
        let Some(cancel) = self.generating.take() else {
            return false;
        };
        cancel.store(true, Ordering::Relaxed);
        true
    }

    fn write_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(writer) = self.writer.clone() else {
            return;
        };
        if self.committing || self.generating.is_some() {
            return;
        }
        let cancel: Arc<AtomicBool> = Arc::default();
        self.generating = Some(cancel.clone());
        self.commit_status = None;
        let before = self.commit_message.read(cx).value();
        let worktree = self.worktree.clone();
        let saves = save_pending(&worktree, cx);
        cx.spawn_in(window, async move |this, cx| {
            let saved = saves.await;
            let stop = cancel.clone();
            let written = match saved {
                Ok(()) => {
                    cx.background_spawn(async move {
                        perihelion_git::cancellable(stop, || {
                            writer.commit_message(&worktree, false)
                        })
                    })
                    .await
                }
                Err(error) => Err(error),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                // Cancelled, or the review moved to another repository.
                if !(this.generating.as_ref()).is_some_and(|now| Arc::ptr_eq(now, &cancel)) {
                    return;
                }
                this.generating = None;
                match written {
                    Ok(message) if this.commit_message.read(cx).value() == before => {
                        this.commit_message
                            .update(cx, |state, cx| state.set_value(message, window, cx));
                    }
                    Ok(_) => {
                        this.commit_status =
                            Some((false, "You typed meanwhile, so your text was kept.".into()));
                    }
                    Err(error) => this.commit_status = Some((true, error.into())),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
