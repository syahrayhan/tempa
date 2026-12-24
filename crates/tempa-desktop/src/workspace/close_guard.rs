//! Closing the window asks first when it would lose a typed commit message, or leave a git
//! step running with no way to stop it or see its result.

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

    /// Whether the window can close now. Otherwise the user is asked.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let running = !self.git_busy.read(cx).is_empty();
        let typed = self
            .reviews
            .iter()
            .any(|(_, view)| view.read(cx).has_commit_message(cx));
        let why = match (running, typed) {
            (false, false) => return true,
            (true, false) => {
                "A git step is still running. It keeps running, but you can't cancel it or see \
                 its result."
            }
            (false, true) => "The commit message you typed will be lost.",
            (true, true) => {
                "A git step is still running. It keeps running, but you can't cancel it or see \
                 its result. The commit message you typed will be lost."
            }
        };
        crate::motion::alert(window, cx, move |alert, _, _| {
            alert
                .title("Close the window?")
                .description(why)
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
}
