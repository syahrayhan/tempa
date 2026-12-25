//! The permissions beside the model picker, and the row that makes room for them.

use super::*;
use gpui_kit::{
    AvailableSpace, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, KeyDownEvent,
    LayoutId, Pixels, Style, component::popover::Popover, point, relative, size,
};

/// Between the model picker and the permissions.
const GAP: f32 = 2.;
/// The model picker is not squeezed below its icon and a few letters.
const PICKER_MIN_W: f32 = 52.;

/// How much of the permissions control there is room for, widest first.
#[derive(Clone, Copy, PartialEq)]
enum Form {
    Label,
    Icon,
    More,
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
        self.runtime_mode != self.settings.runtime_mode && self.has_usable_agent()
    }

    /// A menu of the composer is open and has the keys.
    pub(in crate::workspace) fn composer_menu_open(&self) -> bool {
        self.model_menu_open || (self.permission_menu_open && self.shows_permission_chip())
    }

    /// Opens the permissions where they show.
    pub(in crate::workspace) fn open_permissions(&mut self, cx: &mut Context<Self>) {
        if self.shows_permission_chip() {
            self.permission_menu_open = true;
            self.permission_preview = None;
            cx.notify();
        } else {
            self.open_model_menu(cx);
        }
    }

    /// The model picker, and the permissions in the widest form that fits.
    pub(super) fn picker_and_permissions(&self, busy: bool, cx: &mut Context<Self>) -> FitBeside {
        FitBeside {
            lead: h_flex()
                .w_full()
                .child(self.model_picker(busy, cx))
                .into_any_element(),
            forms: if self.shows_permission_chip() {
                [Form::Label, Form::Icon, Form::More]
                    .map(|form| self.permission_chip(form, cx))
                    .into()
            } else {
                Vec::new()
            },
        }
    }

    fn permission_chip(&self, form: Form, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.runtime_mode;
        let foreground = cx.theme().foreground.opacity(0.8);
        let trigger = Button::new("runtime-mode-chip")
            .custom(timeline::quiet(cx))
            .small()
            .h(px(28.))
            .px_2()
            .map(|button| match form {
                Form::More => button.accessibility_label("More composer controls").child(
                    Icon::new(IconName::Ellipsis)
                        .size(px(16.))
                        .text_color(cx.theme().muted_foreground),
                ),
                _ => button
                    .accessibility_label(format!("Permissions: {}", mode.label()))
                    .tooltip(format!(
                        "Permissions: {}. {}",
                        mode.label(),
                        mode.description()
                    ))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .font_medium()
                            .text_color(foreground)
                            .child(
                                Icon::new(permission_icon(mode))
                                    .size(px(16.))
                                    .text_color(foreground),
                            )
                            .when(form == Form::Label, |row| row.child(mode.label())),
                    ),
            });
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
            .track_focus(&self.permission_focus)
            .w(px(288.))
            .px_2()
            .py_1p5()
            .gap_1p5()
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "left" | "up" => this.permission_preview = Some(neighbour(shown, -1)),
                    "right" | "down" => this.permission_preview = Some(neighbour(shown, 1)),
                    "enter" | "space" => this.pick_permission(shown, cx),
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
                        div()
                            .id(SharedString::from(format!(
                                "permission-{}-hover",
                                mode.id()
                            )))
                            .flex_1()
                            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                                if *over {
                                    this.permission_preview = Some(mode);
                                } else if this.permission_preview == Some(mode) {
                                    this.permission_preview = None;
                                }
                                cx.notify();
                            }))
                            .child(
                                Button::new(SharedString::from(format!(
                                    "permission-{}",
                                    mode.id()
                                )))
                                .custom(timeline::quiet(cx))
                                .small()
                                .w_full()
                                .h(px(24.))
                                .icon(Icon::new(permission_icon(mode)).size(px(14.)))
                                .toggled(checked)
                                .when(checked || mode == shown, |button| {
                                    button
                                        .bg(if checked { input.opacity(0.72) } else { accent })
                                        .text_color(foreground)
                                })
                                .accessibility_label(format!(
                                    "{}. {}",
                                    mode.label(),
                                    mode.description()
                                ))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.pick_permission(mode, cx)
                                    }),
                                ),
                            )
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

    fn pick_permission(&mut self, mode: RuntimeMode, cx: &mut Context<Self>) {
        self.permission_menu_open = false;
        self.permission_preview = None;
        if mode != self.runtime_mode {
            self.set_runtime_mode(mode, cx);
        }
        cx.notify();
    }
}

/// `lead` with the widest of `forms` that fits after it, against the right
/// edge. When none fits, the narrowest stays and `lead` gives way.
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
        let style = Style {
            flex_grow: 1.,
            flex_basis: relative(0.).into(),
            min_size: size(px(0.).into(), px(28.).into()),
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
        let lead_w = lead.min((bounds.size.width - form).max(px(PICKER_MIN_W)));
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
                forms: [("label", 80.), ("icon", 30.), ("more", 20.)]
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
            (131., "more", 100.),
            (102., "more", 80.),
            (40., "more", 52.),
        ] {
            let frame = cx.open_window(size(px(400.), px(100.)), |w, app| {
                Root::new(app.new(|_| Row(width)), w, app)
            });
            cx.update_window(frame.into(), |_, w, app| {
                w.render_frame(app);
                let shown: Vec<_> = ["label", "icon", "more"]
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

    #[gpui_kit::test]
    fn arrows_show_a_mode_and_enter_picks_it(cx: &mut TestAppContext) {
        let (view, frame, _, _dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        cx.update_window(frame, |_, w, app| {
            view.update(app, |ws, cx| {
                ws.agents.truncate(1);
                ws.agents[0].available = true;
                ws.agent_ix = 0;
                ws.blocked_named_scope = None;
                ws.composer_scopes = HashSet::from([ws.agents[0].provider_scope()]);
                assert_eq!(ws.runtime_mode, ws.settings.runtime_mode);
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
            assert!(!view.read(app).composer_menu_open());
        })
        .unwrap();
    }
}
