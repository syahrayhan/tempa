//! Settings → General → Navigation entries: which optional links the sidebar's
//! footer shows.

use super::*;

/// The optional links, by the key each is stored under.
pub(crate) const NAVIGATION_ENTRIES: [(&str, &str, IconName); 3] = [
    ("pullRequests", "Pull requests", IconName::GitPullRequest),
    ("issues", "Issues", IconName::CircleDot),
    ("usage", "Usage", IconName::ChartNoAxesColumn),
];

impl SettingsView {
    pub(super) fn navigation_entries_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let hidden = self.settings.hidden_navigation.clone();
        let on = NAVIGATION_ENTRIES
            .iter()
            .filter(|(key, ..)| !hidden.iter().any(|h| h == key))
            .count();
        let shown = format!("{on} of {} on", NAVIGATION_ENTRIES.len());
        let view = cx.weak_entity();
        let button = Button::new("navigation-entries")
            .outline()
            .small()
            .h(px(32.))
            .min_w(px(160.))
            .label(shown.clone())
            .accessibility_label(format!("Navigation entries: {shown}"));
        let locked = self.locked_by(&["hidden_navigation"]);
        // A disabled button still opens a menu, so it gets none.
        let menu = if locked.is_some() {
            managed_note(locked, button.disabled(true))
        } else {
            button
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    NAVIGATION_ENTRIES
                        .into_iter()
                        .fold(menu, |menu, (key, label, icon)| {
                            let view = view.clone();
                            let checked = !hidden.iter().any(|h| h == key);
                            menu.item(
                                PopupMenuItem::new(label)
                                    .icon(icon)
                                    .checked(checked)
                                    .on_click(move |_, _, cx| {
                                        let _ = view.update(cx, |this, cx| {
                                            this.set(cx, |s| {
                                                s.hidden_navigation.retain(|h| h != key);
                                                if checked {
                                                    s.hidden_navigation.push(key.into());
                                                }
                                            })
                                        });
                                    }),
                            )
                        })
                })
                .into_any_element()
        };
        setting_row(
            look,
            "Navigation entries",
            Some("Choose which links appear in the sidebar. Settings always stays visible.".into()),
            menu,
        )
    }
}
