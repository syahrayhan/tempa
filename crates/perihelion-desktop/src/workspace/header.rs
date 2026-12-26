//! The window has no title bar of its own: each column starts with a header
//! that moves the window, like a title bar does.

use gpui_kit::Div;

use gpui_kit::component::tooltip::Tooltip;

use super::*;

/// Room for the macOS traffic lights at the window's left edge.
const TRAFFIC_LIGHTS_W: f32 = 80.;

/// Where the traffic lights sit so they centre on the headers, in points: they are native and
/// keep their size at any zoom.
pub fn traffic_light_position() -> gpui_kit::Point<Pixels> {
    let height = theme::layout::TOPBAR_H_PX * crate::zoom::factor();
    gpui_kit::point(px(16.), px((height - 14.) / 2.))
}

/// A square icon button of the headers and the sidebar.
pub(super) fn icon_button(id: impl Into<gpui_kit::ElementId>, icon: IconName) -> Button {
    Button::new(id).ghost().small().size(px(28.)).icon(icon)
}

/// One that shows or hides a panel, `shown` or not.
pub(super) fn panel_toggle(id: &'static str, icon: IconName, shown: bool, cx: &App) -> Button {
    icon_button(id, icon)
        .text_color(cx.theme().foreground.opacity(0.8))
        .toggled(shown)
        .selected(shown)
}

/// A column header that drags the window. `leftmost` keeps clear of the
/// traffic lights; `rightmost` draws the window buttons on Windows and Linux.
///
/// shortcut: a Linux desktop that puts window buttons on the left gets them at
/// the left of the rightmost column; split them out when someone asks.
pub(super) fn column_header(
    id: &'static str,
    leftmost: bool,
    rightmost: bool,
    content: Div,
    window: &Window,
) -> AnyElement {
    let lights = cfg!(target_os = "macos") && leftmost && !window.is_fullscreen();
    // The bar keeps its drag state per element id, and there are several.
    div()
        .id(id)
        .flex_none()
        .w_full()
        .child(
            TitleBar::new()
                .window_controls(rightmost)
                .on_close_window(|_, window, cx| super::close_guard::request_close(window, cx))
                .h(px(theme::layout::TOPBAR_H_PX))
                .pl(px(if lights {
                    TRAFFIC_LIGHTS_W / crate::zoom::factor()
                } else {
                    12.
                }))
                .bg(gpui_kit::transparent_black())
                .border_b_0()
                .child(
                    // Absolute, so a narrow column cuts the content short
                    // instead of growing to fit it.
                    div()
                        .relative()
                        .size_full()
                        .overflow_hidden()
                        .child(content.absolute().inset_0().items_center().pr_3().gap_1()),
                ),
        )
        .into_any_element()
}

impl Workspace {
    pub(super) fn sidebar_toggle(&self, cx: &mut Context<Self>) -> Button {
        let icon = if self.sidebar_open {
            IconName::PanelLeftClose
        } else {
            IconName::PanelLeft
        };
        icon_button("toggle-sidebar", icon)
            .toggled(self.sidebar_open)
            .accessibility_label("Toggle sidebar")
            .tooltip_with_action("Toggle sidebar", &ToggleSidebar, Some(KEY_CONTEXT))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx)))
    }

    fn history_buttons(&self, cx: &mut Context<Self>) -> Div {
        h_flex()
            .flex_none()
            .child(
                icon_button("history-back", IconName::ArrowLeft)
                    .icon(Icon::new(IconName::ArrowLeft).size_3p5())
                    .w(px(24.))
                    .disabled(self.visited_before.is_empty())
                    .accessibility_label("Go back")
                    .tooltip("Go back")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.visit_history(true, window, cx)),
                    ),
            )
            .child(
                icon_button("history-forward", IconName::ArrowRight)
                    .icon(Icon::new(IconName::ArrowRight).size_3p5())
                    .w(px(24.))
                    .disabled(self.visited_after.is_empty())
                    .accessibility_label("Go forward")
                    .tooltip("Go forward")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.visit_history(false, window, cx)),
                    ),
            )
    }

    /// The header above the sidebar.
    pub(super) fn render_sidebar_header(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let line = || h_flex().flex_none().h(px(28.));
        // Close together: beside the traffic lights the name just fits a sidebar of the usual
        // width. In a narrower one it goes to a second line, which is out of sight.
        let content = h_flex()
            .flex_1()
            .min_w_0()
            .mr_neg_2()
            .child(self.sidebar_toggle(cx))
            .child(
                line()
                    .flex_initial()
                    .min_w_0()
                    .pl_1()
                    .flex_wrap()
                    .content_start()
                    .gap_x_1p5()
                    .overflow_hidden()
                    .child(line().child(img(theme::logo_image(16.)).size(px(16.))))
                    .child(
                        line()
                            .text_sm()
                            .font_medium()
                            .text_color(cx.theme().sidebar_foreground)
                            .child("Perihelion"),
                    ),
            )
            .child(self.history_buttons(cx));
        column_header(
            "sidebar-header",
            true,
            false,
            h_flex().child(content),
            window,
        )
    }

    /// The header above the chat: where you are on the left, what you can open
    /// beside it on the right.
    pub(super) fn render_main_header(
        &self,
        rightmost: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_fork = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.parent_thread_id.is_some());
        let idle = !self.preparing_open()
            && self
                .open
                .as_ref()
                .is_some_and(|open| open.running.is_none() && !open.items.is_empty());
        let content = h_flex()
            .when(!self.sidebar_open, |this| {
                this.child(self.sidebar_toggle(cx))
                    .child(self.history_buttons(cx))
                    .child(self.new_chat_button(cx))
            })
            .child(self.render_breadcrumb(window, cx))
            .when(is_fork && idle, |this| {
                this.child(
                    Button::new("merge-back")
                        .outline()
                        .small()
                        .icon(IconName::GitMerge)
                        .label("Merge back")
                        .tooltip("Copy this fork's work into its parent thread")
                        .on_click(cx.listener(|this, _, window, cx| this.merge_back(window, cx))),
                )
            })
            .when(self.page() == Panel::Chat && self.open.is_some(), |this| {
                this.child(
                    panel_toggle(
                        "toggle-details",
                        IconName::SquareMenu,
                        self.details_shown(),
                        cx,
                    )
                    .accessibility_label("Thread details")
                    .tooltip_with_action("Thread details", &ToggleDetails, Some(KEY_CONTEXT))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_details(cx))),
                )
            })
            // An open panel has them in its own header, at the same place.
            .when(rightmost, |this| this.children(self.panel_toggles(cx)));
        column_header(
            "main-header",
            !self.sidebar_open,
            rightmost,
            content,
            window,
        )
    }

    /// The terminal and right panel buttons, at the window's top right.
    pub(super) fn panel_toggles(&self, cx: &mut Context<Self>) -> Vec<Button> {
        let shown = self.right_panel_shown();
        let right = || panel_toggle("toggle-right-panel", IconName::PanelRight, shown, cx);
        // A page has no terminal, and its panel shows what was opened from it.
        if let Some(panel) = self.page_panel() {
            let none = match self.page() {
                Panel::Issues => "Select an issue first",
                _ => "Select a pull request first",
            };
            let toggle = right().accessibility_label("Right panel");
            return vec![match panel.any {
                false => toggle.disabled(true).tooltip(none),
                true => toggle
                    .tooltip_with_action("Right panel", &ToggleRightPanel, Some(KEY_CONTEXT))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.toggle_right_panel(window, cx)),
                    ),
            }];
        }
        let mut toggles = vec![
            panel_toggle(
                "toggle-terminal",
                IconName::PanelBottom,
                self.terminal_open,
                cx,
            )
            .accessibility_label("Terminal")
            .tooltip_with_action("Terminal", &ToggleTerminal, Some(KEY_CONTEXT))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_terminal(window, cx))),
        ];
        if self.page() == Panel::Chat && self.open.is_some() {
            toggles.push(
                right()
                    .accessibility_label("Right panel")
                    .tooltip_with_action("Right panel", &ToggleRightPanel, Some(KEY_CONTEXT))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.toggle_right_panel(window, cx)),
                    ),
            );
        }
        toggles
    }

    /// `project / chat title`; the project starts a new chat, the title opens
    /// the chat's menu and renames on a double click.
    fn render_breadcrumb(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(page) = self.shown_page().cloned() {
            return page.update(cx, |page, cx| page.header(window, cx));
        }
        let page = match self.page() {
            Panel::Onboarding => Some("Welcome"),
            Panel::Prs => Some("Pull requests"),
            Panel::Issues => Some("Issues"),
            Panel::Board => Some("Board"),
            Panel::Usage => Some("Usage"),
            Panel::Chat | Panel::Memory | Panel::Settings => None,
        };
        let (Some(open), None) = (&self.open, page) else {
            return div()
                .flex_1()
                .min_w_0()
                .truncate()
                .pl_2()
                .text_sm()
                .font_medium()
                .child(page.unwrap_or("Perihelion"))
                .into_any_element();
        };
        if self.renaming_thread.as_ref() == Some(&open.thread.id) && self.renaming_in_header {
            return h_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.rename_input).small().px_2()),
                )
                .child(
                    icon_button("header-rename-cancel", IconName::X)
                        .accessibility_label("Cancel rename")
                        .tooltip("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.renaming_thread = None;
                            cx.notify();
                        })),
                )
                .into_any_element();
        }
        let owner = cx.entity().downgrade();
        let project_id = open.project.id.clone();
        let project = open.project.clone();
        let (repos, meta) = self
            .projects
            .iter()
            .find(|entry| entry.project.id == project.id)
            .map(|entry| (entry.repos.clone(), entry.meta.clone()))
            .unwrap_or_default();
        let project_owner = owner.clone();
        let new_chat = SharedString::from(format!("New chat in {}", project.name));
        let icon = meta.icon.clone();
        let menu_thread = open.thread.id.clone();
        let rename_id = open.thread.id.clone();
        let flags = self.thread_flags(&open.thread);
        let changes = open.changes.len();
        let compare_open = self.compare_bar_open;
        h_flex()
            .flex_1()
            .min_w_0()
            .pl_2()
            .gap_3()
            .items_center()
            .text_sm()
            .font_medium()
            .child(
                h_flex()
                    .id("header-project")
                    .min_w_0()
                    .gap_1p5()
                    .items_center()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_color(cx.theme().muted_foreground)
                    .hover(|style| style.text_color(cx.theme().foreground))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.new_thread(&project_id, window, cx)
                    }))
                    .child(identity::project_tile(
                        &open.project.name,
                        icon.as_ref(),
                        14.,
                        cx,
                    ))
                    .child(div().min_w_0().truncate().child(open.project.name.clone()))
                    .tooltip(move |window, cx| Tooltip::new(new_chat.clone()).build(window, cx))
                    .context_menu(move |menu, _, _| {
                        Self::project_menu(menu, &project_owner, &project, &repos, &meta)
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(cx.theme().muted_foreground)
                    .child("/"),
            )
            .child(
                div()
                    .id("header-title")
                    .group("header-title")
                    .min_w(px(40.))
                    // Before the button takes the press for its menu.
                    .capture_any_mouse_down(cx.listener(
                        move |this, event: &gpui_kit::MouseDownEvent, window, cx| {
                            if event.button == MouseButton::Left && event.click_count == 2 {
                                cx.stop_propagation();
                                window.prevent_default();
                                this.start_rename(rename_id.clone(), true, window, cx);
                            }
                        },
                    ))
                    .child(
                        Button::new("thread-actions-menu")
                            .text()
                            .small()
                            .gap_1()
                            .h(px(28.))
                            .max_w_full()
                            .label(open.thread.title.clone())
                            .child(
                                div()
                                    .flex_none()
                                    .invisible()
                                    .group_hover("header-title", |caret| caret.visible())
                                    .child(
                                        Icon::new(IconName::ChevronDown)
                                            .size_3p5()
                                            .text_color(cx.theme().muted_foreground),
                                    ),
                            )
                            .tooltip(open.thread.title.clone())
                            .accessibility_label("Thread actions")
                            .dropdown_menu(move |menu, window, cx| {
                                let menu =
                                    Self::open_chat_menu(menu, &owner, changes, compare_open);
                                Self::thread_menu(
                                    menu.separator(),
                                    &owner,
                                    &menu_thread,
                                    flags,
                                    true,
                                    window,
                                    cx,
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    /// Actions that only make sense for the chat on screen.
    fn open_chat_menu(
        menu: PopupMenu,
        owner: &WeakEntity<Self>,
        changes: usize,
        compare_open: bool,
    ) -> PopupMenu {
        let review_label = if changes > 0 {
            format!("Review changes ({changes})")
        } else {
            "Review changes".to_owned()
        };
        let act = |label: String, run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let owner = owner.clone();
            render::context_menu::command(label).on_click(move |_, window, cx| {
                let _ = owner.update(cx, |this, cx| run(this, window, cx));
            })
        };
        menu.item(act("Find in thread".into(), |this, window, cx| {
            this.open_thread_find(window, cx)
        }))
        .item(act(review_label, |this, window, cx| {
            this.open_review(window, cx)
        }))
        .item(act("Rich file preview".into(), |this, window, cx| {
            this.open_preview(None, window, cx)
        }))
        .item(act("Delegate subagent".into(), |this, window, cx| {
            this.toggle_delegate_bar(window, cx)
        }))
        .item(act(
            if compare_open {
                "Close compare agents".into()
            } else {
                "Compare agents".into()
            },
            |this, window, cx| {
                if this.compare_bar_open {
                    this.compare_bar_open = false;
                    cx.notify();
                } else {
                    this.open_compare_bar("", window, cx);
                }
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use crate::workspace::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_double_click_on_the_title_renames_the_chat(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let mut on = |act: &dyn Fn(&mut gpui_kit::Window, &mut gpui_kit::App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        on(&|window, app| owner.update(app, |view, cx| view.open_thread(&ids[0], window, cx)));
        on(&|window, app| window.double_click("thread-actions-menu", app));
        on(&|_, app| {
            let view = owner.read(app);
            assert_eq!(view.renaming_thread.as_ref(), Some(&ids[0]));
            assert!(view.renaming_in_header);
        });
    }
}
