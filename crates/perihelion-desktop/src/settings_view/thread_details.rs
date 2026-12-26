//! Appearance, "Thread details": which rows the thread details card shows.

use super::*;
use crate::workspace::details_rows::ITEMS;

impl SettingsView {
    /// Whether the card shows the row `id`. Git actions are their own setting.
    fn detail_shown(&self, id: &str) -> bool {
        match id {
            "git" => self.settings.show_git_actions,
            _ => !self.settings.hidden_details.iter().any(|item| item == id),
        }
    }

    pub(super) fn render_thread_details_row(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shown = ITEMS.map(|(id, label)| (id, label, self.detail_shown(id)));
        let on = shown.iter().filter(|(_, _, on)| *on).count();
        let locked = self.locked_by(&["hidden_details", "show_git_actions"]);
        let owner = cx.entity().downgrade();
        let button = Button::new("thread-details-rows")
            .outline()
            .small()
            .label(format!("{on} of {} on", ITEMS.len()))
            .accessibility_label("Show in thread details");
        // A disabled button still opens a menu, so a locked one gets none.
        let control = if locked.is_some() {
            managed_note(locked, button.disabled(true))
        } else {
            let menu = button.dropdown_menu(move |menu, _, _| {
                let reset = owner.clone();
                let menu = menu.label("Show in thread details");
                shown
                    .iter()
                    .fold(menu, |menu, &(id, label, on)| {
                        let owner = owner.clone();
                        menu.item(PopupMenuItem::new(label).checked(on).on_click(
                            move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.set(cx, |s| {
                                        if id == "git" {
                                            s.show_git_actions = !on;
                                            return;
                                        }
                                        s.hidden_details.retain(|item| item != id);
                                        if on {
                                            s.hidden_details.push(id.to_owned());
                                        }
                                    })
                                });
                            },
                        ))
                    })
                    .separator()
                    .item(
                        PopupMenuItem::new("Reset to default").on_click(move |_, _, cx| {
                            let _ = reset.update(cx, |this, cx| {
                                this.set(cx, |s| {
                                    s.hidden_details.clear();
                                    s.show_git_actions = false;
                                })
                            });
                        }),
                    )
            });
            menu.into_any_element()
        };
        setting_row(
            look,
            "Thread details",
            Some(
                "Choose what the thread details card shows. On the card, right-click for this list."
                    .into(),
            ),
            control,
        )
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use gpui_kit::component::Root;
    use gpui_kit::test::TestWindowExt as _;

    use super::*;

    #[gpui_kit::test]
    fn a_locked_row_list_opens_no_menu(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let path = data.path().join("policy.json");
        std::fs::write(
            &path,
            r#"{"schemaVersion":1,"organization":"Example Corp",
                "settings":{"hidden_details":{"value":["pr"],"locked":true}}}"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let owner = std::fs::metadata(&path).unwrap().uid();
        engine.load_managed_policy(&path, owner).unwrap();
        cx.update(gpui_kit::init);
        let window = cx.open_window(gpui_kit::size(px(1200.), px(3700.)), |window, app| {
            let settings = app.new(|cx| {
                let mut view = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                view.select_tab(SettingsTab::Appearance, window, cx);
                view
            });
            Root::new(settings, window, app)
        });
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            window.render_frame(app);
            window.click("thread-details-rows", app);
            window.render_frame(app);
            assert!(
                window.try_find("popup-menu").is_none(),
                "no menu to pick from"
            );
        })
        .unwrap();
    }
}
