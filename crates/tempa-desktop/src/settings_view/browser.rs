//! The Browser tab.

use gpui_kit::component::{
    Sizable as _,
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::{AnyElement, Context, IntoElement as _, SharedString, px};
use tempa_engine::{AppSettings, BROWSER_ZOOM_LEVELS, BrowserAppearance};

use super::{Group, Look, Sections, SettingsView, card, section_with_action, setting_row};
use crate::motion::Button;

impl SettingsView {
    pub(super) fn render_browser_tab(&self, cx: &mut Context<Self>) -> Sections {
        let look = Look::new(cx);
        let s = &self.settings;
        let zoom = self.choice(
            "browser-zoom",
            "Default browser zoom",
            BROWSER_ZOOM_LEVELS
                .into_iter()
                .map(|level| (format!("{level}%").into(), level))
                .collect(),
            s.browser_zoom,
            |s, v| s.browser_zoom = v,
            cx,
        );
        let appearance = self.segmented(
            "browser-appearance",
            &BrowserAppearance::ALL
                .iter()
                .map(|&value| (value.label(), value))
                .collect::<Vec<_>>(),
            s.browser_appearance,
            |this, v, _, cx| this.set(cx, |s| s.browser_appearance = v),
            cx,
        );
        let rows = vec![
            setting_row(
                &look,
                "Default browser zoom",
                Some("Page zoom the browser pane starts with.".into()),
                zoom,
            ),
            setting_row(
                &look,
                "Default browser appearance",
                Some(
                    "The color scheme pages are told to prefer. System follows your OS setting."
                        .into(),
                ),
                appearance,
            ),
        ];
        vec![(
            Group::Browser,
            section_with_action(&look, Group::Browser.title(), None, card(&look, rows)),
        )]
    }

    /// A drop-down for a setting with more choices than a segmented control holds.
    fn choice<T: Clone + PartialEq + 'static>(
        &self,
        id: &'static str,
        label: &'static str,
        options: Vec<(SharedString, T)>,
        current: T,
        apply: fn(&mut AppSettings, T),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shown = options
            .iter()
            .find(|(_, value)| *value == current)
            .map(|(name, _)| name.clone())
            .unwrap_or_default();
        let view = cx.weak_entity();
        Button::new(id)
            .outline()
            .small()
            .label(shown)
            .accessibility_label(label)
            .dropdown_menu(move |menu, _, _| {
                options.iter().fold(
                    menu.scrollable(true).max_h(px(320.)),
                    |menu, (name, value)| {
                        let (view, value) = (view.clone(), value.clone());
                        menu.item(
                            PopupMenuItem::new(name.clone())
                                .checked(value == current)
                                .on_click(move |_, _, cx| {
                                    let value = value.clone();
                                    let _ = view.update(cx, |this, cx| {
                                        this.set(cx, |s| apply(s, value));
                                    });
                                }),
                        )
                    },
                )
            })
            .into_any_element()
    }
}
