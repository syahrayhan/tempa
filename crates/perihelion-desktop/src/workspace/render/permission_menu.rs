//! The permissions beside the model picker, and the row that makes room for them.

use super::*;
use gpui_kit::{
    AvailableSpace, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, KeyBinding,
    KeyDownEvent, LayoutId, NoAction, Pixels, Style, component::popover::Popover, point, relative,
    size,
};

const KEY_CONTEXT: &str = "PerihelionPermissions";

/// Between the model picker and the permissions.
const GAP: f32 = 2.;
/// The model picker is not squeezed below its icon and a few letters.
const PICKER_MIN_W: f32 = 52.;
/// The permissions as an icon only.
const ICON_W: f32 = 32.;

/// Tab moves among the modes, as the arrows do, instead of out of the menu.
pub(in crate::workspace) fn init(cx: &mut App) {
    cx.bind_keys(["tab", "shift-tab"].map(|key| KeyBinding::new(key, NoAction, Some(KEY_CONTEXT))));
}

/// The mode `step` places from `shown`, stopping at both ends.
fn neighbour(shown: RuntimeMode, step: isize) -> RuntimeMode {
    let all = RuntimeMode::ALL;
    let at = all.iter().position(|mode| *mode == shown).unwrap_or(0);
    all[at.saturating_add_signed(step).min(all.len() - 1)]
}

impl Workspace {
    /// The permissions show beside the picker while they differ from the
    /// default of the settings. The picker's bottom edge always has them.
    fn shows_permission_chip(&self) -> bool {
        (self.runtime_mode != self.settings.runtime_mode || self.strip_has_permissions())
            && self.has_usable_agent()
    }

    /// A menu of the composer is open and has the keys.
    pub(in crate::workspace) fn composer_menu_open(&self, window: &Window) -> bool {
        self.panel == Panel::Chat
            && self.open.is_some()
            && !self.chat_covered(window)
            && (self.model_menu_open
                || self.strip.menu.is_some()
                || (self.permission_menu_open && self.shows_permission_chip()))
    }

    /// Closes the composer's menus, which belong to the chat they opened in.
    pub(in crate::workspace) fn close_composer_menus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.permission_menu_open = false;
        self.permission_preview = None;
        self.strip.menu = None;
        if std::mem::take(&mut self.model_menu_open) {
            self.model_rail = None;
            self.model_search
                .update(cx, |state, cx| state.set_value("", window, cx));
        }
    }

    /// Opens the permissions where they show.
    pub(in crate::workspace) fn open_permissions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.covered(cx) || self.panel != Panel::Chat || self.open.is_none() {
            return;
        }
        self.uncover_chat(window, cx);
        self.close_composer_menus(window, cx);
        if self.shows_permission_chip() {
            // The menu gives the keys back to what had them, not to a picker
            // that just closed.
            self.composer
                .update(cx, |state, cx| state.focus(window, cx));
            self.permission_menu_open = true;
            self.permission_preview = None;
            cx.notify();
        } else {
            self.open_model_menu_from_key(window, cx);
        }
    }

    /// The model picker, and the permissions in the widest form that fits.
    pub(super) fn picker_and_permissions(&self, busy: bool, cx: &mut Context<Self>) -> FitBeside {
        FitBeside {
            lead: h_flex()
                .w_full()
                .child(self.model_picker(busy, cx))
                .into_any_element(),
            // A chat not started has them on the line under the composer.
            forms: if self.shows_permission_chip() && !self.strip_has_permissions() {
                [true, false]
                    .map(|labelled| self.permission_chip(labelled, cx))
                    .into()
            } else {
                Vec::new()
            },
        }
    }

    pub(super) fn permission_chip(&self, labelled: bool, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.runtime_mode;
        // On the line under the composer it looks like its neighbours.
        let strip = self.strip_has_permissions();
        let (foreground, icon) = if strip {
            (cx.theme().muted_foreground, px(14.))
        } else {
            (cx.theme().foreground.opacity(0.8), px(16.))
        };
        let trigger = Button::new("runtime-mode-chip")
            .custom(timeline::quiet(cx))
            .small()
            .h(px(28.))
            .px_2()
            .accessibility_label(format!("Permissions: {}", mode.label()))
            .tooltip(format!(
                "Permissions: {}. {}",
                mode.label(),
                mode.description()
            ))
            .child(
                h_flex()
                    .gap_1p5()
                    .map(|row| {
                        if strip {
                            row.text_xs()
                        } else {
                            row.font_medium()
                        }
                    })
                    .text_color(foreground)
                    .child(
                        Icon::new(permission_icon(mode))
                            .size(icon)
                            .text_color(foreground),
                    )
                    .when(labelled, |row| row.child(mode.label())),
            );
        Popover::new("permission-menu")
            .anchor(gpui_kit::Anchor::BottomLeft)
            .open(self.permission_menu_open)
            .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                this.permission_menu_open = *open;
                this.permission_preview = None;
                cx.notify();
            }))
            .track_focus(&self.permission_focus)
            .trigger(trigger)
            .p_1()
            .child(self.render_permission_menu(cx))
            .into_any_element()
    }

    /// One row of modes with the shown one named below it. Pointing at a mode,
    /// or the arrow keys, show what it does before it is picked.
    fn render_permission_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.runtime_mode;
        let shown = self.permission_preview.unwrap_or(current);
        let muted = cx.theme().muted_foreground;
        let foreground = cx.theme().foreground;
        let input = cx.theme().input;
        let accent = cx.theme().accent;
        v_flex()
            .id("permission-modes")
            .test_support()
            .key_context(KEY_CONTEXT)
            .role(gpui_kit::Role::ListBox)
            .aria_label("Permissions")
            .track_focus(&self.permission_focus)
            .w(px(288.))
            .px_2()
            .py_1p5()
            .gap_1p5()
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let back = event.keystroke.modifiers.shift;
                match event.keystroke.key.as_str() {
                    "tab" if back => this.permission_preview = Some(neighbour(shown, -1)),
                    "tab" => this.permission_preview = Some(neighbour(shown, 1)),
                    "left" | "up" => this.permission_preview = Some(neighbour(shown, -1)),
                    "right" | "down" => this.permission_preview = Some(neighbour(shown, 1)),
                    "enter" | "space" => this.pick_permission(shown, window, cx),
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                div()
                    .text_xs()
                    .font_medium()
                    .text_color(muted)
                    .child("Permissions"),
            )
            .child(
                h_flex()
                    .p_0p5()
                    .rounded(px(10.))
                    .bg(input.opacity(0.4))
                    .children(RuntimeMode::ALL.iter().map(|&mode| {
                        let checked = mode == current;
                        h_flex()
                            .id(SharedString::from(format!("permission-{}", mode.id())))
                            .test_support()
                            .role(gpui_kit::Role::ListBoxOption)
                            .aria_label(format!("{}. {}", mode.label(), mode.description()))
                            .aria_selected(checked)
                            .when(mode == shown, |row| row.aria_active_descendant())
                            .flex_1()
                            .h(px(24.))
                            .justify_center()
                            .rounded(cx.theme().radius)
                            .text_color(muted)
                            .when(checked || mode == shown, |row| {
                                row.bg(if checked { input.opacity(0.72) } else { accent })
                                    .text_color(foreground)
                            })
                            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                                if *over {
                                    this.permission_preview = Some(mode);
                                } else if this.permission_preview == Some(mode) {
                                    this.permission_preview = None;
                                }
                                cx.notify();
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.pick_permission(mode, window, cx)
                            }))
                            .child(Icon::new(permission_icon(mode)).size(px(14.)))
                    })),
            )
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .text_color(if shown == current { foreground } else { muted })
                            .child(shown.label()),
                    )
                    // Two lines, so the menu keeps its height from mode to mode.
                    .child(
                        div()
                            .min_h(px(32.))
                            .text_xs()
                            .line_height(px(16.))
                            .text_color(muted)
                            .child(shown.description()),
                    ),
            )
            .into_any_element()
    }

    fn pick_permission(&mut self, mode: RuntimeMode, window: &mut Window, cx: &mut Context<Self>) {
        self.permission_menu_open = false;
        self.permission_preview = None;
        if mode != self.runtime_mode {
            self.set_runtime_mode(mode, cx);
        }
        // The popover cannot give the focus back when the default hides it.
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }
}

/// `lead` with the widest of `forms` that fits after it, against the right
/// edge. When none fits, the narrowest stays and `lead` gives way. In a row that
/// wraps it takes a line of its own rather than less than both need.
pub(super) struct FitBeside {
    lead: AnyElement,
    forms: Vec<AnyElement>,
}

impl Element for FitBeside {
    type RequestLayoutState = ();
    /// The form that shows.
    type PrepaintState = usize;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let form = if self.forms.is_empty() {
            0.
        } else {
            GAP + ICON_W
        };
        let style = Style {
            flex_grow: 1.,
            flex_basis: relative(0.).into(),
            min_size: size(px(PICKER_MIN_W + form).into(), px(28.).into()),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> usize {
        let natural = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
        let lead = self.lead.layout_as_root(natural, window, cx).width;
        let widths: Vec<Pixels> = self
            .forms
            .iter_mut()
            .map(|form| form.layout_as_root(natural, window, cx).width + px(GAP))
            .collect();
        let chosen = widths
            .iter()
            .position(|width| lead + *width <= bounds.size.width)
            .unwrap_or(widths.len().saturating_sub(1));
        let form = widths.get(chosen).copied().unwrap_or_default();
        let lead_w = lead.min(bounds.size.width - form);
        let mut place = |element: &mut AnyElement, left: Pixels, width| {
            let space = size(width, AvailableSpace::MaxContent);
            let height = element.layout_as_root(space, window, cx).height;
            let top = bounds.top() + (bounds.size.height - height) / 2.;
            element.prepaint_at(point(left, top), window, cx);
        };
        let left = bounds.right() - lead_w - form;
        // Its own width when it fits: a rounded one could cut the last letter.
        let space = if lead_w < lead {
            AvailableSpace::Definite(lead_w)
        } else {
            AvailableSpace::MaxContent
        };
        place(&mut self.lead, left, space);
        if let Some(form) = self.forms.get_mut(chosen) {
            place(form, left + lead_w + px(GAP), AvailableSpace::MaxContent);
        }
        chosen
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        chosen: &mut usize,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.lead.paint(window, cx);
        if let Some(form) = self.forms.get_mut(*chosen) {
            form.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, test::TestWindowExt as _};

    struct Row(f32);

    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let block = |id: &'static str, width: f32| {
                div()
                    .id(id)
                    .test_support()
                    .w(px(width))
                    .h(px(28.))
                    .min_w_0()
            };
            h_flex().w(px(self.0)).child(FitBeside {
                lead: h_flex()
                    .w_full()
                    .child(block("lead", 100.))
                    .into_any_element(),
                forms: [("label", 80.), ("icon", 32.)]
                    .map(|(id, width)| block(id, width).into_any_element())
                    .into(),
            })
        }
    }

    #[gpui_kit::test]
    fn the_widest_form_that_fits_shows_and_then_the_picker_gives_way(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The width of the row, what shows after the picker, the picker's width.
        for (width, form, lead) in [
            (300., "label", 100.),
            (182., "label", 100.),
            (181., "icon", 100.),
            (134., "icon", 100.),
            (114., "icon", 80.),
            (86., "icon", 52.),
        ] {
            let frame = cx.open_window(size(px(400.), px(100.)), |w, app| {
                Root::new(app.new(|_| Row(width)), w, app)
            });
            cx.update_window(frame.into(), |_, w, app| {
                w.render_frame(app);
                let shown: Vec<_> = ["label", "icon"]
                    .into_iter()
                    .filter(|id| w.try_find(*id).is_some())
                    .collect();
                assert_eq!(shown, [form], "at {width}");
                let picker = w.find("lead").bounds();
                assert_eq!(picker.size.width, px(lead), "at {width}");
                let form = w.find(form).bounds();
                assert_eq!(form.left(), picker.right() + px(GAP), "at {width}");
                assert_eq!(form.right(), px(width), "at {width}");
            })
            .unwrap();
        }
    }

    /// Lets the open chat send, as an account that is signed in does.
    fn sign_in(ws: &mut Workspace, cx: &mut Context<Workspace>) {
        ws.agents.truncate(1);
        ws.agents[0].available = true;
        ws.agent_ix = 0;
        ws.blocked_named_scope = None;
        ws.composer_scopes = HashSet::from([ws.agents[0].provider_scope()]);
        assert_eq!(ws.runtime_mode, ws.settings.runtime_mode);
        cx.notify();
    }

    #[gpui_kit::test]
    fn the_controls_of_a_narrow_composer_stay_apart(cx: &mut TestAppContext) {
        let (view, frame, _, _dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        cx.update_window(frame, |_, w, app| {
            view.update(app, |ws, cx| {
                sign_in(ws, cx);
                ws.set_runtime_mode(RuntimeMode::Auto, cx);
                ws.sidebar_open = false;
                ws.composer.update(cx, |s, cx| s.set_value("Next", w, cx));
            });
        })
        .unwrap();
        for width in [320., 400., 480., 900.] {
            gpui_kit::VisualTestContext::from_window(frame, cx)
                .simulate_resize(size(px(width), px(700.)));
            for (running, plan) in [(false, false), (false, true), (true, false), (true, true)] {
                cx.update_window(frame, |_, w, app| {
                    view.update(app, |ws, cx| {
                        ws.interaction_mode = if plan {
                            InteractionMode::Plan
                        } else {
                            InteractionMode::Default
                        };
                        ws.open.as_mut().unwrap().running = running.then(|| "run".into());
                        cx.notify();
                    });
                    w.render_frame(app);
                    let place = format!("{width} px, running {running}, plan {plan}");
                    let inside = w.find("composer").bounds();
                    let ids = ["attach", "plan-toggle", "model-picker-button"];
                    let more = ["runtime-mode-chip", "steer", "queue", "send", "stop"];
                    let shown: Vec<_> = (ids.into_iter().chain(more))
                        .filter_map(|id| Some((id, w.try_find(id)?.bounds())))
                        .collect();
                    assert_eq!(
                        shown.len(),
                        4 + 2 * usize::from(running) + usize::from(plan)
                    );
                    for (at, (id, bounds)) in shown.iter().enumerate() {
                        assert!(
                            bounds.left() >= inside.left() && bounds.right() <= inside.right(),
                            "{place}: {id} {bounds:?} leaves {inside:?}"
                        );
                        for (other, others) in &shown[..at] {
                            assert!(
                                !bounds.intersects(others),
                                "{place}: {id} {bounds:?} over {other} {others:?}"
                            );
                        }
                    }
                })
                .unwrap();
            }
        }
    }

    #[gpui_kit::test]
    fn the_menu_goes_with_its_chat_and_its_page(cx: &mut TestAppContext) {
        let (view, frame, ids, _dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One", "Two"]);
        for leave in [true, false] {
            cx.update_window(frame, |_, w, app| {
                view.update(app, |ws, cx| {
                    ws.panel = Panel::Chat;
                    ws.open_thread(&ids[0], w, cx);
                    sign_in(ws, cx);
                    ws.set_runtime_mode(RuntimeMode::Auto, cx);
                    ws.open_permissions(w, cx);
                    ws.permission_preview = Some(RuntimeMode::FullAccess);
                    assert!(ws.composer_menu_open(w));
                    if leave {
                        ws.open_thread(&ids[1], w, cx);
                        ws.open_thread(&ids[0], w, cx);
                    } else {
                        ws.panel = Panel::Usage;
                        cx.notify();
                    }
                });
                w.render_frame(app);
                let ws = view.read(app);
                assert!(!ws.permission_menu_open && ws.permission_preview.is_none());
                view.update(app, |ws, cx| {
                    let default = ws.settings.runtime_mode;
                    ws.set_runtime_mode(default, cx)
                });
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn the_shortcut_shows_the_chat_and_leaves_one_menu_open(cx: &mut TestAppContext) {
        let (view, frame, _, _dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        cx.update_window(frame, |_, w, app| {
            view.update(app, |ws, cx| {
                sign_in(ws, cx);
                ws.set_runtime_mode(RuntimeMode::Auto, cx);
                ws.open_model_menu(cx);
                ws.open_permissions(w, cx);
                assert!(ws.permission_menu_open && !ws.model_menu_open);
                ws.close_composer_menus(w, cx);
                ws.open_surface(Surface::Files, w, cx);
                ws.toggle_panel_size(w, cx);
                assert!(ws.right_panel_maximized());
            });
            w.render_frame(app);
            view.update(app, |ws, cx| ws.open_permissions(w, cx));
            // The menu hangs on the chip, which was not there before.
            w.render_frame(app);
            w.render_frame(app);
            assert!(!view.read(app).right_panel_maximized());
            assert!(w.try_find("permission-modes").is_some());
            // Covered again, it does not keep the keys.
            view.update(app, |ws, cx| ws.toggle_panel_size(w, cx));
            w.render_frame(app);
            assert!(!view.read(app).permission_menu_open);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn arrows_show_a_mode_and_enter_picks_it(cx: &mut TestAppContext) {
        let (view, frame, _, _dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        cx.update_window(frame, |_, w, app| {
            view.update(app, sign_in);
            w.render_frame(app);
            // A chat not started has its permissions under the composer.
            assert!(w.try_find("runtime-mode-chip").is_some());
            view.update(app, |ws, cx| {
                let open = ws.open.as_mut().unwrap();
                let thread = open.thread.id.clone();
                open.items.push(perihelion_core::Item {
                    id: perihelion_core::ItemId::generate(),
                    thread_id: thread,
                    kind: perihelion_core::ItemKind::UserMessage,
                    text: "started".into(),
                    status: perihelion_core::ItemStatus::Completed,
                    run_id: None,
                    run_ordinal: 0,
                    session_id: None,
                    run_status: None,
                    detail: None,
                    created_at: 1,
                });
                open.transcript.changed(0);
                cx.notify();
            });
            w.render_frame(app);
            assert!(
                w.try_find("runtime-mode-chip").is_none(),
                "the default mode is quiet"
            );
            view.update(app, |ws, cx| ws.set_runtime_mode(RuntimeMode::Auto, cx));
            w.render_frame(app);
            assert!(w.try_find("runtime-mode-chip").is_some());

            let main = if cfg!(target_os = "macos") {
                "cmd"
            } else {
                "ctrl"
            };
            w.press(&format!("{main}-shift-a"), app);
            w.render_frame(app);
            assert!(!view.read(app).model_menu_open);
            assert!(w.try_find("permission-modes").is_some());
        })
        .unwrap();
        // The menu takes the keys after the frame it opens in.
        cx.run_until_parked();
        cx.update_window(frame, |_, w, app| {
            for _ in RuntimeMode::ALL {
                w.press("right", app);
                w.render_frame(app);
            }
            assert_eq!(
                view.read(app).permission_preview,
                Some(RuntimeMode::FullAccess)
            );
            assert_eq!(
                view.read(app).runtime_mode,
                RuntimeMode::Auto,
                "looking at a mode does not pick it"
            );
            // Tab moves among the modes too: what shows is what Enter picks.
            w.press("shift-tab", app);
            w.render_frame(app);
            assert_eq!(view.read(app).permission_preview, Some(RuntimeMode::Auto));
            w.press("tab", app);
            w.render_frame(app);
            w.press("enter", app);
            w.render_frame(app);
            assert_eq!(view.read(app).runtime_mode, RuntimeMode::FullAccess);
            assert!(w.try_find("permission-modes").is_none());

            w.click("runtime-mode-chip", app);
            w.render_frame(app);
            let default = view.read(app).settings.runtime_mode;
            w.click(
                SharedString::from(format!("permission-{}", default.id())),
                app,
            );
            w.render_frame(app);
            assert_eq!(view.read(app).runtime_mode, default);
            assert!(w.try_find("runtime-mode-chip").is_none());
            assert!(!view.read(app).composer_menu_open(w));
        })
        .unwrap();
        // The chip is gone, so the message has the keys again.
        cx.run_until_parked();
        cx.update_window(frame, |_, w, app| {
            w.input("x", app);
            assert_eq!(view.read(app).composer.read(app).value(), "x");
        })
        .unwrap();
    }
}
