//! Settings → Appearance → Panel animations: how long panels take to open and
//! close, with a small window that shows it.

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    slider::{Slider, SliderEvent, SliderState},
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, base::TestSupportExt as _,
    div, prelude::FluentBuilder as _, px, relative,
};
use perihelion_engine::AppSettings;

use super::{Look, SettingsView, managed_note, setting_row};
use crate::motion::{Button, MAX_PANEL_MS, Slide, panel_time};

const STEP_MS: u16 = 25;

pub(super) struct PanelAnimations {
    slider: Entity<SliderState>,
    preview: Slide<()>,
    preview_open: bool,
    /// The share of the preview's panels on screen in this frame.
    shown: f32,
    _changed: Subscription,
}

impl PanelAnimations {
    pub(super) fn new(
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> Self {
        let slider = cx.new(|_| {
            SliderState::new()
                .max(MAX_PANEL_MS.into())
                .step(STEP_MS.into())
                .default_value(f32::from(settings.panel_animation_ms))
        });
        let changed = cx.subscribe_in(&slider, window, |this, _, event: &SliderEvent, _, cx| {
            match event {
                SliderEvent::Change(value) => {
                    this.settings.panel_animation_ms = value.end() as u16;
                    cx.notify();
                }
                // Not on every step of a drag: each save writes to disk.
                SliderEvent::Release(value) => {
                    this.set(cx, |s| s.panel_animation_ms = value.end() as u16)
                }
            }
        });
        Self {
            slider,
            preview: Slide::default(),
            preview_open: true,
            shown: 1.,
            _changed: changed,
        }
    }

    pub(super) fn show(&self, ms: u16, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.slider
            .update(cx, |slider, cx| slider.set_value(f32::from(ms), window, cx));
    }
}

impl SettingsView {
    /// Moves the small window's panels; called once for each frame.
    pub(super) fn move_panel_preview(&mut self, window: &Window, cx: &Context<Self>) {
        let time = panel_time(self.settings.panel_animation_ms, cx);
        let row = &mut self.panel_animations;
        let frame = row.preview.frame((), row.preview_open, time, window, cx);
        row.shown = frame.shown();
    }

    pub(super) fn render_panel_animations(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ms = self.settings.panel_animation_ms;
        let locked = self.locked_by(&["panel_animation_ms"]);
        let theme = cx.theme();
        let shown = self.panel_animations.shown;
        let line = |width: f32, strength: f32| {
            div()
                .h(px(2.))
                .w(relative(width))
                .rounded_full()
                .bg(theme.muted_foreground.opacity(strength))
        };
        let preview = h_flex()
            .id("panel-animation-preview")
            .test_support()
            .focusable()
            .tab_index(0)
            .aria_label("Replay panel animation preview")
            .cursor_pointer()
            .w(px(112.))
            .h(px(40.))
            .p_1()
            .items_stretch()
            .overflow_hidden()
            .rounded(crate::theme::layout::radius_lg())
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(div().w(px(16. * shown)).rounded_md().bg(theme.list_active))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .gap_1()
                            .pt_1()
                            .child(line(1., 0.25))
                            .child(line(0.8, 0.20))
                            .child(line(0.6, 0.15)),
                    )
                    .child(
                        div()
                            .h(px(8. * shown))
                            .bg(theme.foreground.opacity(0.05))
                            .border_color(theme.border)
                            .when(shown > 0., |drawer| drawer.border_t_1()),
                    ),
            )
            .child(div().w(px(20. * shown)).rounded_md().bg(theme.muted))
            .on_click(cx.listener(|this, _, _, cx| {
                let open = &mut this.panel_animations.preview_open;
                *open = !*open;
                cx.notify();
            }));
        let control = h_flex()
            .gap_4()
            .items_center()
            .child(preview)
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .min_w(px(64.))
                            .px_2()
                            .py_1()
                            .rounded(theme.radius)
                            .bg(theme.muted)
                            .text_xs()
                            .text_center()
                            .font_family(theme.mono_font_family.clone())
                            .child(format!("{ms} ms")),
                    )
                    .child(
                        div().w(px(132.)).child(
                            Slider::new(&self.panel_animations.slider)
                                .accessibility_label("Panel animation duration")
                                .disabled(locked.is_some()),
                        ),
                    ),
            )
            .when(ms != AppSettings::default().panel_animation_ms, |row| {
                row.child(
                    Button::new("panel-animation-reset")
                        .ghost()
                        .xsmall()
                        .label("Reset")
                        .accessibility_label("Reset panel animations to default")
                        .disabled(locked.is_some())
                        .on_click(cx.listener(|this, _, window, cx| {
                            let ms = AppSettings::default().panel_animation_ms;
                            this.set(cx, |s| s.panel_animation_ms = ms);
                            this.panel_animations.show(
                                this.settings.panel_animation_ms,
                                window,
                                cx,
                            );
                        })),
                )
            });
        setting_row(
            look,
            "Panel animations",
            Some("Set how fast panels open and close.".into()),
            managed_note(locked, control),
        )
    }
}
