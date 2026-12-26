//! "New projects": where "Add project" starts and how clones are laid out.

use gpui_kit::component::input::{Input, InputEvent, InputState};

use super::*;

pub(super) struct NewProjects {
    base: Entity<InputState>,
    _changed: Subscription,
}

impl NewProjects {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>, base: &str) -> Self {
        let input = new_input(window, cx, "~/", base);
        let changed = cx.subscribe_in(
            &input,
            window,
            |this: &mut SettingsView, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let base = read_text(input, cx).trim().to_owned();
                    this.set(cx, |s| s.add_project_base = base);
                }
            },
        );
        Self {
            base: input,
            _changed: changed,
        }
    }

    pub(super) fn show(&self, base: &str, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.base.update(cx, |input, cx| {
            input.set_value(base.to_owned(), window, cx);
        });
    }
}

impl SettingsView {
    pub(super) fn new_project_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let locked = self.locked_by(&["add_project_base"]);
        vec![
            setting_row(
                look,
                "Add project starts in",
                Some("Leave empty to use \"~/\". Clones go in this folder unless you choose another.".into()),
                managed_note(
                    locked.clone(),
                    div().w(px(288.)).child(
                        Input::new(&self.new_projects.base)
                            .id("add-project-base")
                            .disabled(locked.is_some()),
                    ),
                ),
            ),
            self.switch_row(
                look,
                "clone-into-host-folders",
                "Clone into host folders",
                "Clones go to github.com/owner/repo under the folder above, like ghq.",
                self.settings.clone_into_host_folders,
                |s, v| s.clone_into_host_folders = v,
                cx,
            ),
        ]
    }
}
