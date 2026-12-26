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
        let owner = cx.entity().downgrade();
        let button = Button::new("thread-details-rows")
            .outline()
            .small()
            .label(format!("{on} of {} on", ITEMS.len()))
            .accessibility_label("Show in thread details")
            .dropdown_menu(move |menu, _, _| {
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
        setting_row(
            look,
            "Thread details",
            Some(
                "Choose what the thread details card shows. On the card, right-click for this list."
                    .into(),
            ),
            button,
        )
    }
}
