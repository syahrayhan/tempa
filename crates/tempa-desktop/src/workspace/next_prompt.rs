//! The message the agent predicts you will write next, shown in the empty
//! composer as in T3 Code. Tab or Right takes it, Escape puts it away.

use super::*;
use gpui_kit::component::input::{Escape, IndentInline, MoveRight};

/// What the composer says with no prediction to show.
pub(super) const PLACEHOLDER: &str = "Ask anything. @ files, / commands";

#[derive(Default)]
pub(super) struct NextPrompt {
    predicted: HashMap<ThreadId, String>,
    /// The hint the composer was last given; none is its own.
    shown: Option<SharedString>,
}

impl NextPrompt {
    /// Keeps what the agent predicts for a chat, or forgets it.
    pub(super) fn set(&mut self, thread: ThreadId, text: Option<String>) {
        match text {
            Some(text) => self.predicted.insert(thread, text),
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
        let text = self.next_prompt.predicted.get(&open.thread.id)?;
        (self.settings.suggest_next_prompt && !self.preparing_open()).then_some(text.as_str())
    }

    /// The prediction, while the composer is empty and has the keys.
    fn prompt_to_accept(&self, window: &Window, cx: &App) -> Option<String> {
        let composer = self.composer.read(cx);
        (composer.focus_handle(cx).is_focused(window)
            && !composer.is_composing()
            && composer.value().is_empty())
        .then(|| self.offered_prompt().map(str::to_owned))?
    }

    /// Writes the prediction, or the usual hint, where the composer is empty.
    pub(super) fn sync_next_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_prediction_is_taken_with_tab_and_put_away_with_escape(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            let predict = |app: &mut App, w: &mut Window| {
                owner.update(app, |view, cx| {
                    view.next_prompt
                        .set(ids[0].clone(), Some("run\nthe tests".into()));
                    view.composer.update(cx, |input, cx| {
                        input.set_value("", w, cx);
                        input.focus(w, cx);
                    });
                    cx.notify();
                });
                w.render_frame(app);
            };
            owner.update(app, |view, cx| view.open_thread(&ids[0], w, cx));
            predict(app, w);
            let hint = |app: &App| {
                let shown = owner.read(app).next_prompt.shown.clone();
                shown.map_or(PLACEHOLDER.into(), |hint| hint.to_string())
            };
            assert_eq!(hint(app), "run the tests  (Tab)");
            for key in ["tab", "right"] {
                predict(app, w);
                w.press(key, app);
                w.render_frame(app);
                assert_eq!(owner.read(app).composer.read(app).value(), "run\nthe tests");
                assert_eq!(hint(app), PLACEHOLDER);
            }
            predict(app, w);
            w.press("escape", app);
            w.render_frame(app);
            assert_eq!(hint(app), PLACEHOLDER);
            assert_eq!(owner.read(app).composer.read(app).value(), "");
            // Turned off, nothing is offered.
            owner.update(app, |view, _| view.settings.suggest_next_prompt = false);
            predict(app, w);
            assert_eq!(hint(app), PLACEHOLDER);
        })
        .unwrap();
    }
}
