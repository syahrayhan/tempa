//! Keeps the shortcuts in step with `keybindings.json`, and tells its conditions what the
//! window shows.

use std::time::Duration;

use gpui_kit::KeyContext;

use super::*;
use crate::keybindings::STATE_NAMES;
use crate::keybindings_file;
use right_panel::Surface;

const LOOK_EVERY: Duration = Duration::from_secs(1);

impl Workspace {
    /// Reads the file again when it changes on disk, and names what is wrong with it.
    pub(super) fn watch_keybindings(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut seen = 0;
            loop {
                let Ok(path) = this.update(cx, |this, cx| {
                    let generation = keybindings_file::generation(cx);
                    if generation != seen {
                        seen = generation;
                        this.say_keybinding_problems(cx);
                    }
                    keybindings_file::path(&this.engine)
                }) else {
                    break;
                };
                cx.background_executor().timer(LOOK_EVERY).await;
                let Ok(since) = this.update(cx, |_, cx| keybindings_file::generation(cx)) else {
                    break;
                };
                let text = cx
                    .background_spawn(async move { perihelion_engine::keybindings_text(&path) })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        keybindings_file::apply_reading(&this.engine, since, text, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn say_keybinding_problems(&mut self, cx: &mut Context<Self>) {
        let problems = keybindings_file::problems(cx);
        let Some(first) = problems.first() else {
            return;
        };
        let more = match problems.len() - 1 {
            0 => String::new(),
            more => format!(" {more} more on Settings, Keybindings."),
        };
        self.notice = Some(format!("{first}{more}").into());
        cx.notify();
    }

    /// The window's key context, with the states a shortcut's condition can ask for.
    pub(super) fn root_key_context(&self, cx: &App) -> KeyContext {
        let open = self.open.as_ref();
        let holds = |name: &str| match name {
            // Asked every frame, so without the copy `current_draft` makes.
            "composerEmpty" => {
                !self.composer_has_draft(cx)
                    && [&self.diff_box, &self.file_box]
                        .iter()
                        .all(|comment| comment.read(cx).draft(cx).is_none())
            }
            "draftThreadRoute" => {
                open.is_some_and(|open| open.items.is_empty() && open.running.is_none())
            }
            "previewOpen" => self.right_panel_shown() && self.surface() == Some(Surface::Browser),
            "rightPanelOpen" => self.right_panel_shown(),
            "terminalOpen" => self.terminal_open || self.surface() == Some(Surface::Terminal),
            "turnRunning" => self.turn_running(),
            _ => false,
        };
        let mut context = KeyContext::default();
        context.add(KEY_CONTEXT);
        // The list takes every key itself.
        if self.recent.is_open() {
            context.add(crate::keybindings::KEYS_HELD);
        }
        for name in STATE_NAMES.iter().filter(|name| holds(name)) {
            context.add(*name);
        }
        context
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::memory_window;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn conditions_see_what_the_window_shows(cx: &mut TestAppContext) {
        // A shell is started.
        cx.executor().allow_parking();
        let (owner, window, ids, _dirs) = memory_window(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| view.open_thread(&ids[0], w, cx));
            w.render_frame(app);
            let context = owner.read(app).root_key_context(app);
            assert!(context.contains("composerEmpty") && context.contains("draftThreadRoute"));
            assert!(!context.contains("terminalOpen") && !context.contains("turnRunning"));
            owner.update(app, |view, cx| {
                view.composer
                    .update(cx, |input, cx| input.set_value("x", w, cx));
                assert!(!view.root_key_context(cx).contains("composerEmpty"));
            });
            owner.update(app, |view, cx| view.show_terminal(w, cx));
            w.render_frame(app);
            assert!(
                owner
                    .read(app)
                    .root_key_context(app)
                    .contains("terminalOpen")
            );
        })
        .unwrap();
    }
}
