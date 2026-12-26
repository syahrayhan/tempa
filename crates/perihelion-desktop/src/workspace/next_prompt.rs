//! The message the agent predicts you will write next, shown in the empty
//! composer as in T3 Code. Tab or Right takes it, Escape puts it away.

use super::*;
use gpui_kit::component::input::{Escape, IndentInline, MoveRight};

/// What the composer says with no prediction to show.
pub(super) const PLACEHOLDER: &str = "Ask anything. @ files, $ skills, / commands";

/// One prediction and who made it.
pub(super) struct Predicted {
    pub(super) text: String,
    /// The agent's process and session.
    pub(super) key: String,
    pub(super) generation: u64,
    pub(super) session: String,
}

#[derive(Default)]
pub(super) struct NextPrompt {
    predicted: HashMap<ThreadId, Predicted>,
    /// The hint the composer was last given; none is its own.
    pub(super) shown: Option<SharedString>,
}

impl NextPrompt {
    /// Keeps what the agent predicts for a chat, or forgets it.
    pub(super) fn set(&mut self, thread: ThreadId, predicted: Option<Predicted>) {
        match predicted {
            Some(predicted) => self.predicted.insert(thread, predicted),
            None => self.predicted.remove(&thread),
        };
    }

    pub(super) fn forget(&mut self, thread: &ThreadId) {
        self.predicted.remove(thread);
    }
}

impl Workspace {
    /// The prediction the empty composer of the open chat shows.
    fn offered_prompt(&self) -> Option<&str> {
        let open = self.open.as_ref().filter(|open| open.running.is_none())?;
        let predicted = self.next_prompt.predicted.get(&open.thread.id)?;
        (self.settings.suggest_next_prompt
            && !self.preparing_open()
            // A fresh session cannot see what the suggestion refers to.
            && !self.fresh_session_due(&open.thread.id))
        .then_some(predicted.text.as_str())
    }

    /// Forgets a prediction whose agent has exited, restarted or been changed.
    fn forget_stale_prompt(&mut self) {
        let Some(thread) = self.open.as_ref().map(|open| &open.thread.id) else {
            return;
        };
        let Some(predicted) = self.next_prompt.predicted.get(thread) else {
            return;
        };
        let alive = self.live.get(&predicted.key).is_some_and(|live| {
            live.generation == predicted.generation
                && live.native.as_ref() == Some(&predicted.session)
                && !live.connection.is_closed()
        });
        let chosen = self
            .agents
            .get(self.agent_ix)
            .is_some_and(|choice| turn::live_key(thread, choice) == predicted.key);
        if !(alive && chosen) {
            let thread = thread.clone();
            self.next_prompt.forget(&thread);
        }
    }

    /// The prediction, while the composer is empty and has the keys.
    fn prompt_to_accept(&self, window: &Window, cx: &App) -> Option<String> {
        let composer = self.composer.read(cx);
        (composer.focus_handle(cx).is_focused(window)
            && !composer.is_composing()
            && composer.value().is_empty()
            // The open stash list has the keys.
            && self.stash_menu_row(cx).is_none())
        .then(|| self.offered_prompt().map(str::to_owned))?
    }

    /// Writes the prediction, or the usual hint, where the composer is empty.
    pub(super) fn sync_next_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.forget_stale_prompt();
        let hint: SharedString = match self.offered_prompt() {
            Some(text) => {
                let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
                format!("{line}  (Tab)").into()
            }
            None => PLACEHOLDER.into(),
        };
        if self.next_prompt.shown.as_deref().unwrap_or(PLACEHOLDER) != hint.as_ref() {
            self.next_prompt.shown = Some(hint.clone());
            self.composer
                .update(cx, |state, cx| state.set_placeholder(hint, window, cx));
        }
    }

    fn accept_next_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.prompt_to_accept(window, cx) else {
            return;
        };
        self.dismiss_next_prompt(cx);
        let end = text.len();
        self.composer.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.set_selected_range(end..end, cx);
        });
        self.schedule_composer_draft_save(cx);
        cx.stop_propagation();
    }

    fn dismiss_next_prompt(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = &self.open {
            self.next_prompt.predicted.remove(&open.thread.id);
            cx.notify();
        }
    }

    /// Gives a shown prediction its keys, which the composer and the window
    /// would otherwise take.
    pub(super) fn with_next_prompt(
        &self,
        composer: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        div()
            .w_full()
            .capture_action(
                cx.listener(|this, _: &IndentInline, window, cx| {
                    this.accept_next_prompt(window, cx)
                }),
            )
            .capture_action(
                cx.listener(|this, _: &MoveRight, window, cx| this.accept_next_prompt(window, cx)),
            )
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.prompt_to_accept(window, cx).is_some() {
                    this.dismiss_next_prompt(cx);
                    cx.stop_propagation();
                }
            }))
            .child(composer)
    }
}
