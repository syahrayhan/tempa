//! What Settings must not lose when it closes: text that was typed but not
//! saved, and work that is still running.

use super::registry::SignIn;
use super::{SettingsTab, SettingsView, read_text};
use gpui_kit::{App, Context, FocusHandle, Window};
use perihelion_core::ProjectId;

impl SettingsView {
    /// Whether closing for good would lose something. The workspace then shows
    /// this same view again instead of a new one.
    pub(crate) fn unfinished(&self, cx: &App) -> bool {
        let settings = &self.settings;
        let running = self.auth_terminal.is_some()
            || self.auth_starting.is_some()
            || self.pruning
            || !self.removing.is_empty()
            || !self.signing_out.is_empty()
            || !self.key_sign_ins.is_empty()
            || !self.registry.busy.is_empty()
            || self
                .registry
                .sign_in
                .values()
                .any(|state| matches!(state, SignIn::Loading | SignIn::Waiting(_)));
        // These forms hold saved values: only a change counts. Those put aside
        // for another provider all hold one.
        let edited = self.instance.typed(cx) || !self.page.drafts.is_empty();
        let typed = [
            &self.new_label,
            &self.new_program,
            &self.new_model,
            &self.auth_code_input,
            &self.wf_name,
            &self.wf_trigger,
            &self.wf_prompt,
        ]
        .into_iter()
        .any(|input| !read_text(input, cx).is_empty())
            || !self.new_args.read(cx).value().trim().is_empty();
        let changed = [
            (&self.linear, &settings.linear_workspace),
            (&self.jira, &settings.jira_site),
        ]
        .into_iter()
        .any(|(input, saved)| read_text(input, cx) != saved.trim())
            || self.permission_rules.read(cx).value().trim() != settings.permission_rules.trim();
        running
            || edited
            || typed
            || changed
            || self.mcp.typed(cx)
            || self.writing.unfinished(cx)
            || self.voice.unfinished(cx)
            || self.portable.typed(cx)
            || self.appearance.importing(cx)
    }

    /// Shows this view again, with what was saved elsewhere meanwhile.
    pub(crate) fn resume(
        &mut self,
        current_project: Option<ProjectId>,
        providers: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.catch_up(window, cx);
        self.appearance.show_fonts(&self.settings, window, cx);
        self.writing.show(&self.settings, window, cx);
        self.current_project = current_project;
        self.scope.stale = true;
        self.projects = self.engine.projects().unwrap_or_default();
        self.custom_providers = self.engine.custom_providers().unwrap_or_default();
        self.refresh_agents();
        self.reload_tasks(cx);
        // A failed read of the registry is tried again.
        self.registry.error = None;
        if providers {
            self.select_tab(SettingsTab::Providers, window, cx);
        } else {
            // As in a new view: a login may have changed meanwhile, and a theme was put aside.
            self.probe_all_auth(cx);
            self.open_registry(cx);
            if self.tab == SettingsTab::Appearance {
                self.restore_theme_editor(window, cx);
            }
        }
        cx.notify();
    }

    /// Whether the sign-in terminal has the keyboard.
    pub(crate) fn terminal_focused(&self, window: &Window, cx: &App) -> bool {
        self.auth_terminal.as_ref().is_some_and(|auth| {
            auth.view
                .read(cx)
                .focus_handle()
                .contains_focused(window, cx)
        })
    }

    /// Holds Tab inside Settings.
    pub(crate) fn trap(&self) -> FocusHandle {
        self.trap.clone()
    }
}

#[cfg(test)]
impl SettingsView {
    pub(crate) fn type_workflow_prompt(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = text.to_owned();
        self.wf_prompt
            .update(cx, |state, cx| state.set_value(text, window, cx));
    }

    pub(crate) fn workflow_prompt(&self, cx: &App) -> String {
        read_text(&self.wf_prompt, cx)
    }

    pub(crate) fn search_text(&self, cx: &App) -> String {
        read_text(&self.search, cx)
    }

    pub(crate) fn chat_width(&self) -> perihelion_engine::ChatWidth {
        self.settings.message_width
    }

    pub(crate) fn restore_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_defaults(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn a_running_sign_in_keeps_the_view(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = perihelion_engine::Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let window =
            cx.add_window(|window, cx| SettingsView::new_unprobed(engine, None, window, cx));
        window
            .update(cx, |this, _, cx| {
                assert!(!this.unfinished(cx));
                for (state, running) in [
                    (SignIn::Loading, true),
                    (SignIn::Waiting("Browser".into()), true),
                    (SignIn::Done("Signed in".into()), false),
                ] {
                    this.registry.sign_in.insert("agent".into(), state);
                    assert_eq!(this.unfinished(cx), running);
                }
                let sign_in = crate::settings_view::KeySignIn {
                    cancel: Default::default(),
                    ended: async_channel::bounded(1).1,
                };
                this.key_sign_ins.insert("account".into(), sign_in);
                assert!(this.unfinished(cx));
            })
            .unwrap();
    }
}
