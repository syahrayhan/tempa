//! Sized viewports: the device toolbar and the box the page is laid out in.

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, button::ButtonVariants as _, h_flex, input::Input, v_flex,
};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, canvas, div, px,
};
use gpui_kit::{assets::IconName, prelude::FluentBuilder as _};
use perihelion_engine::{BrowserViewport, RESPONSIVE_VIEWPORT, VIEWPORT_PRESETS, fit_viewport};

use super::BrowserView;
use crate::motion::Button;

/// Space around a sized page.
const MARGIN: f32 = 8.;

impl BrowserView {
    pub(super) fn set_viewport(&mut self, viewport: BrowserViewport, cx: &mut Context<Self>) {
        self.picking_device = false;
        if self.viewport != viewport {
            self.viewport = viewport;
            cx.notify();
        }
    }

    /// The device toolbar on or off.
    pub(super) fn toggle_device_toolbar(&mut self, cx: &mut Context<Self>) {
        let viewport = match self.viewport.size() {
            Some(_) => BrowserViewport::Fill,
            None => {
                // The size the page has now, so showing the toolbar moves nothing.
                let (width, height) = self.area.get();
                let zoom = self.layout_zoom();
                let side = |length: f32, fallback: u16| {
                    Some((length / zoom) as u16)
                        .filter(|&side| side > 0)
                        .unwrap_or(fallback)
                        .max(perihelion_engine::VIEWPORT_MIN_SIDE)
                };
                BrowserViewport::freeform(
                    side(width, RESPONSIVE_VIEWPORT.0),
                    side(height, RESPONSIVE_VIEWPORT.1),
                )
                .unwrap_or_default()
            }
        };
        self.set_viewport(viewport, cx);
    }

    /// The page zoom the native view needs, which shrinks with a viewport
    /// larger than the pane.
    pub(super) fn page_zoom(&self) -> f64 {
        match self.layout_size() {
            Some(device) => {
                let fitted = fit_viewport(self.available(), device, self.layout_zoom()).2;
                f64::from(fitted * crate::zoom::factor())
            }
            None => f64::from(self.zoom) / 100.,
        }
    }

    /// The page's zoom in the window's own points, which the window's zoom enlarges. So a
    /// sized page is laid out at its size whatever that is.
    fn layout_zoom(&self) -> f32 {
        f32::from(self.zoom) / 100. / crate::zoom::factor()
    }

    fn available(&self) -> (f32, f32) {
        let (width, height) = self.area.get();
        (
            (width - 2. * MARGIN).max(0.),
            (height - 2. * MARGIN).max(0.),
        )
    }

    /// The page filling the pane, or centred at its viewport's size.
    pub(super) fn frame_page(&self, page: impl IntoElement, cx: &mut Context<Self>) -> AnyElement {
        let area = self.area.clone();
        let view = cx.weak_entity();
        let measure = canvas(
            move |bounds, _, cx| {
                let size = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                if area.replace(size) != size {
                    let view = view.clone();
                    cx.defer(move |cx| {
                        let _ = view.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let frame = div().child(page);
        let frame = match self.layout_size() {
            Some(device) => {
                let (width, height, _) = fit_viewport(self.available(), device, self.layout_zoom());
                frame.w(px(width)).h(px(height))
            }
            None => frame.size_full(),
        };
        div()
            .size_full()
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .when(self.layout_size().is_some(), |this| {
                this.bg(cx.theme().muted)
            })
            .child(measure)
            .child(frame)
            .into_any_element()
    }

    /// Choosing a device, typing a size, rotating and closing. The device
    /// list sits in the pane, not in a menu: the native page draws over menus.
    pub(super) fn render_device_toolbar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let size = self.viewport.size()?;
        self.size_fields.sync(size, window, cx);
        let field = |input, label: &'static str| {
            div()
                .w(px(72.))
                .child(Input::new(input).aria_label(label).xsmall())
        };
        let bar = h_flex()
            .id("browser-device-toolbar")
            .gap_2()
            .px_3()
            .py_1()
            .items_center()
            .justify_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("browser-device")
                    .ghost()
                    .xsmall()
                    .label(self.viewport.label())
                    .accessibility_label("Browser device preset")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.picking_device = !this.picking_device;
                        cx.notify();
                    })),
            )
            .child(field(&self.size_fields.width, "Viewport width"))
            .child(div().text_xs().child("×"))
            .child(field(&self.size_fields.height, "Viewport height"))
            .child(
                Button::new("browser-rotate")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RotateCw)
                    .accessibility_label("Rotate viewport")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_viewport(this.viewport.rotated(), cx);
                    })),
            )
            .child(
                Button::new("browser-device-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .accessibility_label("Close device toolbar")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_viewport(BrowserViewport::Fill, cx);
                    })),
            );
        let list =
            self.picking_device.then(|| {
                let responsive = (
                    "Responsive",
                    String::new(),
                    BrowserViewport::freeform(size.0, size.1),
                );
                let devices = VIEWPORT_PRESETS.iter().map(|preset| {
                    (
                        preset.label,
                        format!("{} × {}", preset.width, preset.height),
                        BrowserViewport::preset(preset.id),
                    )
                });
                v_flex()
                    .id("browser-device-list")
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .children(std::iter::once(responsive).chain(devices).map(
                        |(label, detail, viewport)| {
                            Button::new(SharedString::from(format!("browser-device-{label}")))
                                .ghost()
                                .xsmall()
                                .w_full()
                                .flex_none()
                                .accessibility_label(label)
                                .child(h_flex().w_full().justify_between().child(label).child(
                                    div().text_color(cx.theme().muted_foreground).child(detail),
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(viewport) = viewport.clone() {
                                        this.set_viewport(viewport, cx);
                                    }
                                }))
                        },
                    ))
            });
        Some(v_flex().child(bar).children(list).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext, base::Root, size};

    #[gpui_kit::test]
    fn the_device_toolbar_follows_the_setting_and_rotates_and_closes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(size(px(700.), px(500.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("browser-device-toolbar").is_none());
            let settings = perihelion_engine::AppSettings {
                browser_viewport: BrowserViewport::preset("iphone-12-pro").unwrap(),
                ..Default::default()
            };
            view.update(app, |view, cx| view.apply_settings(&settings, cx));
            window.render_frame(app);
            assert_eq!(view.read(app).viewport.label(), "iPhone 12 Pro");
            // Leaving an untouched field keeps the preset.
            view.update(app, |view, cx| {
                view.size_fields
                    .width
                    .update(cx, |field, cx| field.focus(window, cx));
            });
            window.render_frame(app);
            window.press("enter", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            assert_eq!(view.read(app).viewport.label(), "iPhone 12 Pro");
            window.render_frame(app);
            window.click("browser-rotate", app);
            assert_eq!(view.read(app).viewport.size(), Some((844, 390)));
            window.render_frame(app);
            window.click("browser-device", app);
            window.render_frame(app);
            window.click("browser-device-Responsive", app);
            assert_eq!(view.read(app).viewport.label(), "Responsive");
            window.render_frame(app);
            window.click("browser-device-close", app);
            assert_eq!(view.read(app).viewport, BrowserViewport::Fill);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_sized_page_keeps_its_size_when_the_window_is_zoomed(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.open_window(size(px(700.), px(500.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            Root::new(view, window, app)
        });
        let view = window
            .update(cx, |root, _, _| {
                root.view().clone().downcast::<BrowserView>().unwrap()
            })
            .unwrap();
        view.update(cx, |view, cx| {
            view.area.set((1000., 1000.));
            view.viewport = BrowserViewport::preset("iphone-12-pro").unwrap();
            for factor in [1., 1.2, 1. / 1.2] {
                crate::zoom::set_factor(factor);
                // What the native view lays out: its frame in screen points over its page zoom.
                let device = view.layout_size().unwrap();
                let (width, ..) = fit_viewport(view.available(), device, view.layout_zoom());
                let css = f64::from(width * factor) / view.page_zoom();
                assert!((css - 390.).abs() < 0.5, "{css} at {factor}");
            }
            // The toolbar starts at the size the filled page has.
            crate::zoom::set_factor(1.2);
            view.viewport = BrowserViewport::Fill;
            view.toggle_device_toolbar(cx);
            assert_eq!(view.viewport.size(), Some((1200, 1200)));
            crate::zoom::set_factor(1.);
        });
    }
}
