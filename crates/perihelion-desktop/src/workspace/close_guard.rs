//! Closing the window asks first when it would lose a typed commit message, pull request
//! text or setting, or leave a git step running with no way to stop it or see its result.

use gpui_kit::component::button::ButtonVariant;
use gpui_kit::{App, Context, Global, WeakEntity, Window};

use super::Workspace;

struct Guarded(WeakEntity<Workspace>);

impl Global for Guarded {}

/// Closes the window from outside the workspace: the title bar's own close button.
pub(super) fn request_close(window: &mut Window, cx: &mut App) {
    match cx.try_global::<Guarded>().and_then(|g| g.0.upgrade()) {
        Some(workspace) => {
            workspace.update(cx, |workspace, cx| workspace.close_window(window, cx));
        }
        None => window.remove_window(),
    }
}

impl Workspace {
    /// Puts the question in front of the system's close button too.
    pub(super) fn guard_close(window: &mut Window, cx: &mut Context<Self>) {
        let workspace = cx.weak_entity();
        cx.set_global(Guarded(workspace.clone()));
        // Quitting from the Dock or the system asks nobody: save what can be.
        let handle = window.window_handle();
        cx.on_app_quit(move |workspace, cx| {
            let _ = handle.update(cx, |_, window, cx| workspace.commit_settings(window, cx));
            let view = workspace.settings_view.as_ref();
            let writes = view.map_or_else(Vec::new, |(view, _)| view.read(cx).env_writes());
            // The system gives this a moment, no more.
            async move {
                for write in writes {
                    let _ = write.recv().await;
                }
            }
        })
        .detach();
        window.on_window_should_close(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| workspace.may_close(window, cx))
                .unwrap_or(true)
        });
    }

    pub(super) fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_close(window, cx) {
            window.remove_window();
        }
    }

    /// Saves what is typed in Settings, shown or not, and says what would
    /// still be lost.
    pub(super) fn commit_settings(
        &self,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<&'static str> {
        let view = self.settings_view.as_ref()?.0.clone();
        view.update(cx, |view, cx| view.commit_forms(window, cx))
    }

    /// Whether the window can close now. Otherwise the user is asked.
    pub(super) fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.attachment_previews.ask_about_drawing(cx) {
            return false;
        }
        let running = !self.git_busy.read(cx).is_empty();
        let typed = self
            .reviews
            .iter()
            .any(|(_, view)| view.read(cx).has_commit_message(cx));
        let pr_text = self
            .pull_requests
            .iter()
            .any(|(_, view)| view.read(cx).has_unsaved_text(cx))
            || self
                .list_pages
                .views()
                .any(|page| page.read(cx).has_unsaved_text(cx));
        // Elsewhere than macOS, closing the last window quits (see `main.rs`).
        let quits = !cfg!(target_os = "macos");
        let unsaved = self.commit_settings(window, cx);
        let why: Vec<_> = self
            .unsent_warning("close")
            .into_iter()
            .chain(close_warning(running, typed, pr_text, unsaved, quits))
            .collect();
        if why.is_empty() {
            return true;
        }
        let why = why.join(" ");
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            alert
                .title("Close the window?")
                .description(why.clone())
                .confirm()
                .ok_text("Close window")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(|_, window, _| {
                    window.remove_window();
                    true
                })
        });
        false
    }

    /// What `leaving` now would do to a message still on its way.
    pub(super) fn unsent_warning(&self, leaving: &str) -> Option<String> {
        if !self.actions.waiting.is_empty() {
            return Some(format!(
                "A message is still waiting for a project action. If you {leaving} now, it \
                 will not be sent and may be lost."
            ));
        }
        if self.sending_draft.is_empty() {
            return None;
        }
        Some(if self.strip.making.is_empty() {
            format!(
                "A message is still being sent to several models. If you {leaving} now, some \
                 chats may not start and the message may be lost."
            )
        } else {
            format!(
                "A message is still being sent. If you {leaving} now, it may not be sent and \
                 may be lost."
            )
        })
    }

    /// Quits, after asking when a message is still on its way or a typed setting would be lost.
    pub(super) fn quit_when_safe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.attachment_previews.ask_about_drawing(cx) {
            return;
        }
        let unsaved = self.commit_settings(window, cx).map(str::to_owned);
        let why: Vec<_> = self
            .unsent_warning("quit")
            .into_iter()
            .chain(unsaved)
            .collect();
        if why.is_empty() {
            cx.quit();
            return;
        }
        let why = why.join(" ");
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            alert
                .title("Quit Perihelion?")
                .description(why.clone())
                .confirm()
                .ok_text("Quit")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(|_, _, cx| {
                    cx.quit();
                    true
                })
        });
    }
}

/// What closing the window would lose, if anything. `quits` where that ends Perihelion, and so
/// may end a git step with it.
fn close_warning(
    running: bool,
    typed: bool,
    pr_text: bool,
    unsaved: Option<&'static str>,
    quits: bool,
) -> Option<String> {
    let step = running.then_some(if quits {
        "A git step is still running. Closing the window quits Perihelion, so the step may stop \
         partway and you won't see its result."
    } else {
        "A git step is still running. It keeps running, but you can't cancel it or see its \
         result."
    });
    let lost = [
        typed.then_some("The commit message you typed will be lost."),
        pr_text.then_some("The pull request text you typed will be lost."),
        unsaved,
    ];
    let why: Vec<_> = step.into_iter().chain(lost.into_iter().flatten()).collect();
    (!why.is_empty()).then(|| why.join(" "))
}

#[cfg(test)]
mod tests {
    use super::close_warning;

    #[test]
    fn a_step_is_only_said_to_keep_running_where_perihelion_stays_open() {
        for typed in [false, true] {
            let stays = close_warning(true, typed, false, None, false).unwrap();
            let quits = close_warning(true, typed, false, None, true).unwrap();
            assert!(stays.contains("keeps running"), "{stays}");
            assert!(!quits.contains("keeps running"), "{quits}");
            assert!(quits.contains("quits Perihelion"), "{quits}");
            assert_eq!(quits.contains("commit message"), typed);
        }
        assert_eq!(close_warning(false, false, false, None, true), None);
    }

    #[gpui_kit::test]
    fn closing_the_window_saves_the_field_still_focused(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::{AppContext as _, test::TestWindowExt as _};

        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        let key = if cfg!(target_os = "macos") {
            "cmd-,"
        } else {
            "ctrl-,"
        };
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            w.press(key, app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            let settings = owner.read(app).settings_view.as_ref().unwrap().0.clone();
            settings.update(app, |this, cx| {
                this.type_display_name("codex", "Work", w, cx)
            });
            w.render_frame(app);
            assert!(owner.update(app, |this, cx| this.may_close(w, cx)));
            // What cannot be saved asks first.
            settings.update(app, |this, cx| this.type_model_id("half-typed", w, cx));
            assert!(!owner.update(app, |this, cx| this.may_close(w, cx)));
        })
        .unwrap();
        cx.run_until_parked();
        let engine = owner.read_with(cx, |ws, _| ws.engine.clone());
        assert_eq!(engine.settings().unwrap().name_of("codex"), Some("Work"));
        // Quitting from the Dock waits for a variable that is written elsewhere,
        // and for one typed again while that write still runs.
        cx.update_window(window, |_, w, app| {
            let settings = owner.read(app).settings_view.as_ref().unwrap().0.clone();
            settings.update(app, |this, cx| {
                this.type_variable("FIRST", w, cx);
                this.commit_forms(w, cx);
                this.type_variable("TYPED", w, cx);
            });
        })
        .unwrap();
        cx.quit();
        let saved = engine.settings().unwrap();
        assert_eq!(saved.provider_env["codex"].len(), 1);
        assert_eq!(saved.provider_env["codex"][0].name, "TYPED");
    }
}
