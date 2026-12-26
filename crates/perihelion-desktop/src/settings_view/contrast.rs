//! Settings → Appearance → Contrast: how strongly text and lines stand out.

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    slider::{Slider, SliderEvent, SliderState},
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, ParentElement as _, Styled as _, Subscription,
    Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_engine::AppSettings;

use super::{Look, SettingsView, managed_note, setting_row};
use crate::motion::Button;
use crate::theme;

pub(super) struct Contrast {
    slider: Entity<SliderState>,
    _changed: Subscription,
}

impl Contrast {
    pub(super) fn new(
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> Self {
        let slider = cx.new(|_| {
            SliderState::new()
                .min(50.)
                .max(200.)
                .step(5.)
                .default_value(f32::from(settings.appearance_contrast))
        });
        let changed = cx.subscribe_in(
            &slider,
            window,
            |this, _, event: &SliderEvent, window, cx| {
                match event {
                    SliderEvent::Change(value) => {
                        this.settings.appearance_contrast = value.end() as u16;
                        theme::apply_contrast(this.settings.appearance_contrast, window, cx);
                        cx.notify();
                    }
                    // Not on every step of a drag: each save writes to disk.
                    SliderEvent::Release(value) => {
                        this.set(cx, |s| s.appearance_contrast = value.end() as u16)
                    }
                }
            },
        );
        Self {
            slider,
            _changed: changed,
        }
    }

    pub(super) fn show(&self, percent: u16, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.slider.update(cx, |slider, cx| {
            slider.set_value(f32::from(percent), window, cx)
        });
    }
}

impl SettingsView {
    pub(super) fn render_contrast(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let percent = self.settings.appearance_contrast;
        let locked = self.locked_by(&["appearance_contrast"]);
        let theme = cx.theme();
        let control = h_flex()
            .gap_3()
            .items_center()
            .child(
                div()
                    .min_w(px(56.))
                    .px_2()
                    .py_1()
                    .rounded(theme.radius)
                    .bg(theme.muted)
                    .text_xs()
                    .text_center()
                    .font_family(theme.mono_font_family.clone())
                    .child(format!("{percent}%")),
            )
            .child(
                div().w(px(132.)).child(
                    Slider::new(&self.contrast.slider)
                        .accessibility_label("Contrast")
                        .disabled(locked.is_some()),
                ),
            )
            .when(percent != 100, |row| {
                row.child(
                    Button::new("contrast-reset")
                        .ghost()
                        .xsmall()
                        .label("Reset")
                        .accessibility_label("Reset contrast to default")
                        .disabled(locked.is_some())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.set(cx, |s| s.appearance_contrast = 100);
                            this.contrast.show(100, window, cx);
                            theme::apply_contrast(100, window, cx);
                        })),
                )
            });
        setting_row(
            look,
            "Contrast",
            Some("Adjust the contrast of colors and borders across the interface.".into()),
            managed_note(locked, control),
        )
    }
}
