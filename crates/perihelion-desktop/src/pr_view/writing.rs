//! The pull request form's "Generate": a title and a body written from the branch.

use super::*;

impl PrView {
    /// What writes pull request text here; `None` hides "Generate".
    pub(crate) fn set_writer(&mut self, writer: Option<Writer>, cx: &mut Context<Self>) {
        self.writer = writer;
        cx.notify();
    }

    /// Fills the form, asking first when it holds text; stops the writing when
    /// it already runs.
    pub(super) fn generate_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (title, body) = self.form_text(cx);
        if self.stop_generating() {
            cx.notify();
        } else if title.is_empty() && body.is_empty() {
            self.write_text(window, cx);
        } else {
            let owner = cx.entity().downgrade();
            confirm_replace(
                "Replace your title and description?",
                window,
                cx,
                move |window, cx| {
                    let _ = owner.update(cx, |this, cx| this.write_text(window, cx));
                },
            );
        }
    }

    /// Whether there was text being written, now cancelled.
    pub(super) fn stop_generating(&mut self) -> bool {
        let Some(cancel) = self.generating.take() else {
            return false;
        };
        cancel.store(true, Ordering::Relaxed);
        true
    }

    fn form_text(&self, cx: &App) -> (SharedString, SharedString) {
        (
            self.title_input.read(cx).value(),
            self.body_input.read(cx).value(),
        )
    }

    fn write_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(writer) = self.writer.clone() else {
            return;
        };
        if self.creating || self.generating.is_some() {
            return;
        }
        let cancel: Arc<AtomicBool> = Arc::default();
        self.generating = Some(cancel.clone());
        self.status = None;
        let before = self.form_text(cx);
        let worktree = self.worktree.clone();
        let stop = cancel.clone();
        let task = cx.background_spawn(async move {
            perihelion_git::cancellable(stop, || {
                writer.pull_request(&worktree, perihelion_engine::WRITE_TIMEOUT)
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let written = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Cancelled, or the panel moved to another repository.
                if !(this.generating.as_ref()).is_some_and(|now| Arc::ptr_eq(now, &cancel)) {
                    return;
                }
                this.generating = None;
                match written {
                    Ok((title, body)) if this.form_text(cx) == before => {
                        this.title_input
                            .update(cx, |state, cx| state.set_value(title, window, cx));
                        this.body_input
                            .update(cx, |state, cx| state.set_value(body, window, cx));
                    }
                    Ok(_) => {
                        let kept = "You typed meanwhile, so your text was kept.".into();
                        this.status = Some((None, false, kept));
                    }
                    Err(error) => this.status = Some((None, true, error.into())),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
