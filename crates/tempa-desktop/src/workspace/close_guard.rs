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
        // Elsewhere than macOS, closing the last window quits (see `main.rs`).
        let quits = !cfg!(target_os = "macos");
        let Some(why) = close_warning(running, typed, quits) else {
            return true;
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

/// What closing the window would lose, if anything. `quits` where that ends Tempa, and so
/// may end a git step with it.
fn close_warning(running: bool, typed: bool, quits: bool) -> Option<&'static str> {
    Some(match (running, typed, quits) {
        (false, false, _) => return None,
        (false, true, _) => "The commit message you typed will be lost.",
        (true, false, false) => {
            "A git step is still running. It keeps running, but you can't cancel it or see its \
             result."
        }
        (true, true, false) => {
            "A git step is still running. It keeps running, but you can't cancel it or see its \
             result. The commit message you typed will be lost."
        }
        (true, false, true) => {
            "A git step is still running. Closing the window quits Tempa, so the step may stop \
             partway and you won't see its result."
        }
        (true, true, true) => {
            "A git step is still running. Closing the window quits Tempa, so the step may stop \
             partway and you won't see its result. The commit message you typed will be lost."
        }
    })
}

#[cfg(test)]
mod tests {
    use super::close_warning;

    #[test]
    fn a_step_is_only_said_to_keep_running_where_tempa_stays_open() {
        for typed in [false, true] {
            let stays = close_warning(true, typed, false).unwrap();
            let quits = close_warning(true, typed, true).unwrap();
            assert!(stays.contains("keeps running"), "{stays}");
            assert!(!quits.contains("keeps running"), "{quits}");
            assert!(quits.contains("quits Tempa"), "{quits}");
            assert_eq!(quits.contains("commit message"), typed);
        }
        assert_eq!(close_warning(false, false, true), None);
    }
}
