//! The open source licences list on the About page.

use super::{Look, SettingsView, escape_clears, new_input, setting_row};
use crate::motion::Button;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
};
use perihelion_engine::open_source_notices;

/// Rows added at a time. The list is too long to lay out at once.
const PAGE: usize = 50;

pub(super) struct LicensePanel {
    open: bool,
    search: Entity<InputState>,
    expanded: Option<usize>,
    shown: usize,
    _changed: Subscription,
}

impl LicensePanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let search = new_input(window, cx, "Search name, version or license", "");
        let changed = cx.subscribe_in(
            &search,
            window,
            |this: &mut SettingsView, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    escape_clears(&this.licenses.search, cx);
                    this.licenses.shown = PAGE;
                    this.licenses.expanded = None;
                    cx.notify();
                }
            },
        );
        Self {
            open: false,
            search,
            expanded: None,
            shown: PAGE,
            _changed: changed,
        }
    }
}

impl SettingsView {
    pub(super) fn license_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let panel = &self.licenses;
        let toggle = Button::new("view-licenses")
            .label(if panel.open { "Hide" } else { "View licenses" })
            .outline()
            .small()
            .on_click(cx.listener(|this, _, _, cx| {
                this.licenses.open = !this.licenses.open;
                cx.notify();
            }));
        let mut rows = vec![setting_row(
            look,
            "Open source licenses",
            Some("Third-party notices for the libraries Perihelion is built from.".into()),
            toggle,
        )];
        if !panel.open {
            return rows;
        }
        let notices = open_source_notices();
        let found = notices.matching(&panel.search.read(cx).value());
        let count = if found.len() == notices.packages.len() {
            format!("{} notices", found.len())
        } else {
            format!("{} of {}", found.len(), notices.packages.len())
        };
        rows.push(
            v_flex()
                .px_4()
                .py_3()
                .gap_1p5()
                .child(
                    Input::new(&panel.search)
                        .cleanable(true)
                        .aria_label("Search licenses"),
                )
                .child(div().text_xs().text_color(look.muted).child(
                    if notices.packages.is_empty() {
                        "Open source notices are unavailable.".to_string()
                    } else if found.is_empty() {
                        "No licenses match that search.".to_string()
                    } else {
                        count
                    },
                ))
                .into_any_element(),
        );
        for &ix in found.iter().take(panel.shown) {
            let notice = &notices.packages[ix];
            let open = panel.expanded == Some(ix);
            let title = format!("{} {}", notice.name, notice.version)
                .trim_end()
                .to_string();
            let header = h_flex()
                .id(("license", ix))
                .focusable()
                .tab_stop(true)
                .aria_label(SharedString::from(format!("{title}, {}", notice.license)))
                .aria_expanded(open)
                .px_4()
                .py_2()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.licenses.expanded = (!open).then_some(ix);
                    cx.notify();
                }))
                .child(
                    Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .xsmall()
                    .text_color(look.muted),
                )
                .child(div().flex_1().min_w_0().truncate().text_sm().child(title))
                .child(
                    div()
                        .text_xs()
                        .text_color(look.muted)
                        .child(notice.license.clone()),
                );
            let mut row = v_flex().child(header);
            if open {
                row = row.child(
                    v_flex()
                        .px_4()
                        .pb_3()
                        .gap_3()
                        .text_xs()
                        .text_color(look.muted)
                        .children(
                            notices
                                .texts(notice)
                                .map(|text| div().child(text.to_string())),
                        ),
                );
            }
            rows.push(row.into_any_element());
        }
        if found.len() > panel.shown {
            rows.push(
                div()
                    .px_4()
                    .py_2()
                    .child(
                        Button::new("more-licenses")
                            .label("Show more")
                            .outline()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.licenses.shown += PAGE;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        rows
    }
}
