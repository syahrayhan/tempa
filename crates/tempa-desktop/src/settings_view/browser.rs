//! The Browser tab.

use gpui_kit::component::{
    Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::{
    AnyElement, Context, IntoElement as _, ParentElement as _, SharedString, Styled as _, div, px,
};
use tempa_engine::{
    AppSettings, BROWSER_ZOOM_LEVELS, BrowserAppearance, BrowserLinkTarget, BrowserSearchEngine,
    BrowserViewport, RESPONSIVE_VIEWPORT, VIEWPORT_PRESETS, is_search_template,
};

use super::{Group, Look, Sections, SettingsView, card, section_with_action, setting_row};
use crate::motion::Button;
use crate::theme;
use gpui_kit::assets::IconName;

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
        let links = self.segmented(
            "browser-link-target",
            &BrowserLinkTarget::ALL
                .iter()
                .map(|&value| (value.label(), value))
                .collect::<Vec<_>>(),
            s.browser_link_target,
            |this, v, _, cx| this.set(cx, |s| s.browser_link_target = v),
            cx,
        );
        let engine = self.choice(
            "browser-search-engine",
            "Search engine",
            BrowserSearchEngine::ALL
                .iter()
                .map(|&value| (value.label().into(), value))
                .collect(),
            s.browser_search_engine,
            |s, v| s.browser_search_engine = v,
            cx,
        );
        // "Responsive" keeps the size on screen; a preset is listed once chosen.
        let (width, height) = s.browser_viewport.size().unwrap_or(RESPONSIVE_VIEWPORT);
        let responsive = s
            .browser_viewport
            .size()
            .filter(|_| s.browser_viewport.preset_id().is_none())
            .unwrap_or(RESPONSIVE_VIEWPORT);
        let mut viewports: Vec<(SharedString, BrowserViewport)> =
            vec![("Fill panel".into(), BrowserViewport::Fill)];
        viewports.extend(
            BrowserViewport::freeform(responsive.0, responsive.1)
                .map(|viewport| ("Responsive".into(), viewport)),
        );
        viewports.extend(VIEWPORT_PRESETS.iter().filter_map(|preset| {
            let viewport = BrowserViewport::preset(preset.id)?;
            // A rotated preset keeps its name.
            let viewport = if s.browser_viewport == viewport.rotated() {
                viewport.rotated()
            } else {
                viewport
            };
            let name = format!("{}  {} × {}", preset.label, preset.width, preset.height);
            Some((name.into(), viewport))
        }));
        let viewport = self.choice(
            "browser-viewport",
            "Default browser viewport",
            viewports,
            s.browser_viewport.clone(),
            |s, v| s.browser_viewport = v,
            cx,
        );
        let sized = s.browser_viewport.size().map(|_| {
            let field = |input, label: &'static str| {
                div()
                    .w(px(80.))
                    .child(Input::new(input).aria_label(label).small())
            };
            let portrait = height >= width;
            h_flex()
                .gap_2()
                .items_center()
                .child(field(&self.browser_size.width, "Default viewport width"))
                .child(div().text_xs().child("×"))
                .child(field(&self.browser_size.height, "Default viewport height"))
                .child(
                    Button::new("browser-viewport-rotate")
                        .ghost()
                        .small()
                        .icon(IconName::RotateCw)
                        .accessibility_label(if portrait {
                            "Rotate to landscape"
                        } else {
                            "Rotate to portrait"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set(cx, |s| {
                                s.browser_viewport = s.browser_viewport.rotated();
                            });
                        })),
                )
        });
        let viewport = h_flex()
            .gap_2()
            .flex_wrap()
            .items_center()
            .child(viewport)
            .children(sized);
        let mut rows = vec![
            setting_row(
                &look,
                "Open links in",
                Some(
                    "Where links in the chat and terminal open. Hold ⌘ or Ctrl while clicking \
                     a link to open it in your default browser either way."
                        .into(),
                ),
                links,
            ),
            setting_row(
                &look,
                "Default browser viewport",
                Some(
                    "Size pages are laid out at. Fill fits the panel; other sizes show the \
                     device toolbar."
                        .into(),
                ),
                viewport,
            ),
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
            setting_row(
                &look,
                "Search engine",
                Some(
                    "What the address bar searches when you type something that isn't a URL."
                        .into(),
                ),
                engine,
            ),
        ];
        if s.browser_search_engine == BrowserSearchEngine::Custom {
            let note = if is_search_template(s.browser_search_url.trim()) {
                "Use %s where the search terms go."
            } else {
                "Enter an http or https URL containing %s. Searches use DuckDuckGo until then."
            };
            let url = div().w(px(260.)).child(
                Input::new(&self.browser_search_url)
                    .aria_label("Custom search URL")
                    .h(theme::layout::input_h()),
            );
            rows.push(setting_row(
                &look,
                "Custom search URL",
                Some(note.into()),
                url,
            ));
        }
        vec![(
            Group::Browser,
            section_with_action(&look, Group::Browser.title(), None, card(&look, rows)),
        )]
    }

    /// A drop-down for a setting with more choices than a segmented control holds.
    pub(super) fn choice<T: Clone + PartialEq + 'static>(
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
