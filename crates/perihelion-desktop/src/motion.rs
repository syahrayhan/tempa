//! Shared motion that does not delay input, focus or layout.

mod row;
mod slide;
pub(crate) use row::Row;
pub(crate) use slide::{MAX_PANEL_MS, Slide, panel_time};

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, App, Bounds, ClickEvent, ElementId, Hsla,
    InteractiveElement, Interactivity, IntoElement, KeyBinding, NoAction, ParentElement, Pixels,
    RenderOnce, SharedString, StyleRefinement, Styled, Transformation, Window, canvas,
    component::{
        ActiveTheme as _, Disableable, Icon, Selectable, Sizable, Size, WindowExt as _,
        button::{Button as KitButton, ButtonVariant, ButtonVariants},
        dialog::{AlertDialog, DialogEntrance, DialogId},
        menu::DropdownMenu,
    },
    div, fill, point, px, relative, size,
};

const PRESS: Duration = Duration::from_millis(40);
const RELEASE: Duration = Duration::from_millis(130);

fn ease_out(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

const SURFACE_TIME: Duration = Duration::from_millis(150);

/// A mounted suggestion or preview can use GPUI's one-shot renderer. Its
/// stable, themed drawing and geometry remain owned by the original element.
pub(crate) trait FadeIn: Styled + IntoElement + Sized + 'static {
    fn reveal(self, id: impl Into<ElementId>) -> AnyElement {
        self.with_animation(
            id,
            Animation::new(SURFACE_TIME).with_easing(ease_out),
            |surface, t| surface.opacity(0.80 + 0.20 * t),
        )
        .into_any_element()
    }
}

impl<E: Styled + IntoElement + Sized + 'static> FadeIn for E {}

/// Fade only when the rendered meaning changes (not on mount, hover, or
/// repeated stream updates). The child keeps its own hit box and handlers.
#[derive(IntoElement)]
pub(crate) struct ChangeFade<Key: Eq + 'static> {
    id: ElementId,
    value: Key,
    child: AnyElement,
}

impl<Key: Eq + 'static> ChangeFade<Key> {
    pub(crate) fn new(id: impl Into<ElementId>, value: Key, child: impl IntoElement) -> Self {
        Self {
            id: id.into(),
            value,
            child: child.into_any_element(),
        }
    }
}

impl<Key: Eq + 'static> RenderOnce for ChangeFade<Key> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id, cx, |_, _| Surface::<Key>::default());
        let alpha = state.update(cx, |surface, cx| {
            surface.frame(Some(self.value), window, cx).opacity()
        });
        div().flex().opacity(alpha).child(self.child)
    }
}

/// Enter in a dialog is for what has the focus, as on a web page: it presses the button there,
/// or submits a form through the field's own event. The kit's binding on the whole dialog says
/// yes instead, also with the focus on Cancel.
pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("enter", NoAction, Some("Dialog"))]);
}

/// Use the existing alert host, including its enter/exit and Reduce Motion
/// policy. A stationary fade keeps confirm/cancel targets from moving.
pub(crate) fn alert(
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(AlertDialog, &mut Window, &mut App) -> AlertDialog + 'static,
) -> DialogId {
    window.open_alert_dialog(cx, move |alert, window, cx| {
        build(alert.entrance(DialogEntrance::Fade), window, cx)
    })
}

/// Observe the live UI target. Only a paint-only remnant can outlive it:
/// no splitter resize, delayed input, or completion callback.
pub(crate) struct Surface<Key> {
    target: Option<Option<Key>>,
    started: Option<Instant>,
    phase: Phase,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl<Key> Default for Surface<Key> {
    fn default() -> Self {
        Self {
            target: None,
            started: None,
            phase: Phase::Idle,
            bounds: Rc::new(Cell::new(None)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Idle,
    Enter(f32),
    Exit(f32),
}

impl<Key: Eq> Surface<Key> {
    fn update(&mut self, target: Option<Key>, now: Instant, reduced: bool) -> Phase {
        if let Some(previous) = &self.target
            && previous != &target
        {
            self.started = Some(now);
        }
        let present = target.is_some();
        self.target = Some(target);
        if reduced {
            self.started = None;
        }
        let Some(started) = self.started else {
            return Phase::Idle;
        };
        let elapsed = now.saturating_duration_since(started);
        if elapsed >= SURFACE_TIME {
            self.started = None;
            return Phase::Idle;
        }
        let t = ease_out(elapsed.as_secs_f32() / SURFACE_TIME.as_secs_f32());
        if present {
            Phase::Enter(t)
        } else {
            Phase::Exit(1. - t)
        }
    }

    pub(crate) fn frame(&mut self, target: Option<Key>, window: &Window, cx: &App) -> SurfaceFrame {
        self.frame_if(target, true, window, cx)
    }

    pub(crate) fn opacity(&self) -> f32 {
        self.phase.opacity()
    }

    pub(crate) fn frame_if(
        &mut self,
        target: Option<Key>,
        animate: bool,
        window: &Window,
        cx: &App,
    ) -> SurfaceFrame {
        let phase = self.update(
            target,
            cx.background_executor().now(),
            !animate || cx.reduce_motion(),
        );
        self.phase = phase;
        if phase != Phase::Idle {
            window.request_animation_frame();
        }
        self.current_frame()
    }

    pub(crate) fn current_frame(&self) -> SurfaceFrame {
        SurfaceFrame {
            phase: self.phase,
            bounds: self.bounds.clone(),
        }
    }
}

pub(crate) enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

pub(crate) struct SurfaceFrame {
    phase: Phase,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl Phase {
    fn opacity(self) -> f32 {
        if let Phase::Enter(t) = self {
            0.80 + 0.20 * t
        } else {
            1.
        }
    }
}

impl SurfaceFrame {
    pub(crate) fn opacity(&self) -> f32 {
        self.phase.opacity()
    }

    pub(crate) fn capture(&self) -> impl IntoElement + use<> {
        let last = self.bounds.clone();
        // Canvas has no hitbox, focus handle or accessibility node.
        canvas(move |bounds, _, _| last.set(Some(bounds)), |_, _, _, _| {})
            .absolute()
            .inset_0()
    }

    pub(crate) fn present(&self, child: AnyElement) -> AnyElement {
        div()
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .opacity(self.opacity())
            .child(child)
            .child(self.capture())
            .into_any_element()
    }

    /// Let layout settle once, then leave a short highlight on the old seam.
    pub(crate) fn seam(&self, edge: Edge, color: Hsla) -> Option<AnyElement> {
        let Phase::Exit(t) = self.phase else {
            return None;
        };
        let last = self.bounds.get()?;
        let thickness = px(2. + t * 8.);
        let region = match edge {
            Edge::Left => Bounds::new(last.origin, size(thickness, last.size.height)),
            Edge::Right => Bounds::new(
                point(last.right() - thickness, last.top()),
                size(thickness, last.size.height),
            ),
            Edge::Top => Bounds::new(last.origin, size(last.size.width, thickness)),
            Edge::Bottom => Bounds::new(
                point(last.left(), last.bottom() - thickness),
                size(last.size.width, thickness),
            ),
        };
        Some(
            canvas(
                |_, _, _| (),
                move |clip, _, window, _| {
                    if clip.intersects(&region) {
                        window.paint_quad(fill(clip.intersect(&region), color.opacity(0.30 * t)));
                    }
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }

    pub(crate) fn palette_exit(&self, scrim: Hsla) -> Option<AnyElement> {
        let Phase::Exit(t) = self.phase else {
            return None;
        };
        self.bounds.get()?;
        // Fade a light remainder of the scrim, not the palette's old input.
        Some(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    window.paint_quad(fill(bounds, scrim.opacity(0.58 * t)));
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }
}

#[derive(Clone, Copy)]
struct Pulse {
    start: Instant,
    from: f32,
}

impl Pulse {
    /// Retarget from the current visual position; repeated clicks do not snap.
    fn restart(previous: Option<Self>, now: Instant) -> Self {
        Self {
            start: now,
            from: previous.and_then(|p| p.sample(now)).unwrap_or(0.),
        }
    }

    fn sample(self, now: Instant) -> Option<f32> {
        let elapsed = now.saturating_duration_since(self.start);
        if elapsed < PRESS {
            let t = elapsed.as_secs_f32() / PRESS.as_secs_f32();
            Some(self.from + (1. - self.from) * ease_out(t))
        } else if elapsed < PRESS + RELEASE {
            let t = (elapsed - PRESS).as_secs_f32() / RELEASE.as_secs_f32();
            Some(1. - ease_out(t))
        } else {
            None
        }
    }
}

#[derive(Default)]
struct Feedback {
    pulse: Cell<Option<Pulse>>,
    popup_open: Cell<bool>,
}

type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Perihelion's shared button. Kit still owns hit testing, hover/held styling,
/// keyboard and accessibility activation, focus, disabled and loading states.
/// Only completed activations replay the glyph pulse; dragging off cancels.
#[derive(IntoElement)]
pub(crate) struct Button {
    id: ElementId,
    inner: KitButton,
    icon: Option<Icon>,
    on_click: Option<OnClick>,
    inert: bool,
    loading: bool,
    ghost: bool,
    /// Nothing but an icon.
    bare: bool,
}

impl Button {
    pub(crate) fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        Self {
            inner: KitButton::new(id.clone()),
            id,
            icon: None,
            on_click: None,
            inert: false,
            loading: false,
            ghost: false,
            bare: true,
        }
    }

    pub(crate) fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    pub(crate) fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    pub(crate) fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.bare = false;
        self.inner = self.inner.label(label);
        self
    }

    pub(crate) fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
        self.inner = self.inner.loading(loading);
        self
    }

    pub(crate) fn tooltip_with_action(
        mut self,
        label: impl Into<SharedString>,
        action: &dyn gpui_kit::Action,
        context: Option<&str>,
    ) -> Self {
        self.inner = self.inner.tooltip_with_action(label, action, context);
        self
    }
}

macro_rules! forward {
    ($name:ident($($parameter:ident: $ty:ty),*)) => {
        pub(crate) fn $name(mut self, $($parameter: $ty),*) -> Self {
            self.inner = self.inner.$name($($parameter),*);
            self
        }
    };
}
impl Button {
    forward!(accessibility_label(value: impl Into<SharedString>));
    forward!(aria_expanded(value: bool));
    forward!(dropdown_caret(value: bool));
    forward!(outline());
    forward!(toggled(value: bool));
    forward!(track_focus(value: &gpui_kit::FocusHandle));
    forward!(tooltip(value: impl Into<SharedString>));
}

impl Styled for Button {
    fn style(&mut self) -> &mut StyleRefinement {
        self.inner.style()
    }
}

impl ParentElement for Button {
    fn extend(&mut self, children: impl IntoIterator<Item = gpui_kit::AnyElement>) {
        self.bare = false;
        self.inner.extend(children);
    }
}

impl InteractiveElement for Button {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.inner.interactivity()
    }
}

impl Selectable for Button {
    fn open(mut self, open: bool) -> Self {
        self.inner = self.inner.open(open);
        self
    }
    fn is_open(&self) -> bool {
        self.inner.is_open()
    }
    fn selected(mut self, selected: bool) -> Self {
        self.inner = self.inner.selected(selected);
        self
    }
    fn is_selected(&self) -> bool {
        self.inner.is_selected()
    }
}

impl ButtonVariants for Button {
    fn with_variant(mut self, variant: ButtonVariant) -> Self {
        self.ghost = variant == ButtonVariant::Ghost;
        self.inner = self.inner.with_variant(variant);
        self
    }
}

impl Sizable for Button {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.inner = self.inner.with_size(size);
        self
    }
    fn prepare_for_toolbar(mut self) -> Self {
        self.inner = self.inner.prepare_for_toolbar();
        self
    }
}

impl Disableable for Button {
    fn disabled(mut self, disabled: bool) -> Self {
        self.inert = disabled;
        self.inner = self.inner.disabled(disabled);
        self
    }
}

impl DropdownMenu for Button {}

impl RenderOnce for Button {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let feedback = window
            .use_keyed_state(self.id, cx, |_, _| Rc::new(Feedback::default()))
            .read(cx)
            .clone();
        let mut inner = self.inner;
        // A bare icon is quieter than text until the pointer is on it.
        if self.ghost && self.bare && !self.inert && inner.style().text.color.is_none() {
            inner = inner.text_color(cx.theme().muted_foreground);
        }
        let enabled = !self.inert && !self.loading && !cx.reduce_motion();
        let now = cx.background_executor().now();
        let open = inner.is_open();
        if !enabled {
            feedback.pulse.set(None);
        } else if open && !feedback.popup_open.get() {
            // Popovers own their own input callback. Their selected/open state
            // is the acknowledgement, so do not install a competing handler.
            feedback
                .pulse
                .set(Some(Pulse::restart(feedback.pulse.get(), now)));
        }
        feedback.popup_open.set(open);
        let active = feedback.pulse.get().and_then(|pulse| pulse.sample(now));
        if active.is_some() {
            window.request_animation_frame();
        } else {
            feedback.pulse.set(None);
        }
        if let Some(icon) = self.icon {
            inner = inner.icon(match active {
                Some(value) => {
                    let s = 1. - 0.18 * value;
                    icon.transform(Transformation::scale(size(s, s)))
                }
                None => icon,
            });
        } else if let Some(value) = active {
            // Text-only controls get the same timing without moving text or
            // introducing a competing hover color on danger/primary variants.
            inner = inner.opacity(1. - 0.12 * value);
        }
        if let Some(on_click) = self.on_click {
            inner = inner.on_click(move |event, window, cx| {
                if !cx.reduce_motion() {
                    feedback.pulse.set(Some(Pulse::restart(
                        feedback.pulse.get(),
                        cx.background_executor().now(),
                    )));
                    window.refresh();
                }
                on_click(event, window, cx);
            });
        }
        inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        AppContext as _, Context, Render, TestAppContext, base::Root, div, px,
        test::TestWindowExt as _,
    };

    #[test]
    fn surface_follows_the_latest_target_and_never_replays_after_reduced_motion() {
        let start = Instant::now();
        let mut panel = Surface::default();
        assert_eq!(panel.update(None, start, false), Phase::Idle);
        assert_eq!(panel.update(Some("Files"), start, false), Phase::Enter(0.));
        let interrupted = start + Duration::from_millis(24);
        assert!(
            matches!(panel.update(Some("Files"), interrupted, false), Phase::Enter(t) if t > 0. && t < 1.)
        );
        assert_eq!(panel.update(None, interrupted, false), Phase::Exit(1.));
        assert_eq!(
            panel.update(Some("Side"), interrupted, false),
            Phase::Enter(0.)
        );
        assert_eq!(
            panel.update(Some("Side"), interrupted + SURFACE_TIME, false),
            Phase::Idle
        );
        assert_eq!(
            panel.update(None, interrupted + SURFACE_TIME, true),
            Phase::Idle
        );
        assert_eq!(
            panel.update(None, interrupted + SURFACE_TIME, false),
            Phase::Idle
        );
    }

    #[test]
    fn status_replays_only_when_its_identity_changes() {
        let start = Instant::now();
        let mut notice = Surface::default();
        assert_eq!(notice.update(None, start, false), Phase::Idle);
        let first = String::from("Needs approval");
        assert_eq!(
            notice.update(Some(first.clone()), start, false),
            Phase::Enter(0.)
        );
        let halfway = start + SURFACE_TIME / 2;
        assert!(
            matches!(notice.update(Some(first.clone()), halfway, false), Phase::Enter(t) if t > 0.)
        );
        assert_eq!(
            notice.update(Some(first), start + SURFACE_TIME, false),
            Phase::Idle
        );
        assert_eq!(
            notice.update(
                Some(String::from("New request")),
                start + SURFACE_TIME,
                false
            ),
            Phase::Enter(0.)
        );
    }

    #[test]
    fn pulse_rises_releases_and_retargets_from_the_current_scale() {
        let start = Instant::now();
        let first = Pulse::restart(None, start);
        assert_eq!(first.sample(start), Some(0.));
        assert_eq!(first.sample(start + PRESS), Some(1.));
        assert_eq!(first.sample(start + PRESS + RELEASE), None);
        let later = start + PRESS + Duration::from_millis(20);
        let before = first.sample(later).unwrap();
        assert!(before > 0. && before < 1.);
        let again = Pulse::restart(Some(first), later);
        assert_eq!(again.sample(later), Some(before));
        assert_eq!(again.sample(later + PRESS), Some(1.));
    }

    struct Harness {
        actions: Rc<Cell<usize>>,
        focus: gpui_kit::FocusHandle,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let action = |id| {
                let actions = self.actions.clone();
                Button::new(id)
                    .icon(gpui_kit::assets::IconName::Plus)
                    .accessibility_label(id)
                    .on_click(move |_, _, _| actions.set(actions.get() + 1))
            };
            let mut normal = action("normal");
            normal.inner = normal.inner.track_focus(&self.focus);
            div()
                .flex()
                .gap_2()
                .child(normal)
                .child(action("disabled").disabled(true))
                .child(action("loading").loading(true))
        }
    }

    #[gpui_kit::test]
    fn shared_button_preserves_single_activation_and_disabled_semantics(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let actions = Rc::new(Cell::new(0));
        let mut focus = None;
        let handle = cx.open_window(size(px(300.), px(100.)), |_, cx| {
            let handle = cx.focus_handle();
            focus = Some(handle.clone());
            Harness {
                actions: actions.clone(),
                focus: handle,
            }
        });
        let focus = focus.unwrap();
        cx.update_window(handle.into(), |_, w, app| {
            w.click("normal", app);
            assert_eq!(actions.get(), 1);
            w.click("disabled", app);
            w.click("loading", app);
            assert_eq!(actions.get(), 1);
            w.drag_to("normal", "disabled", app);
            assert_eq!(actions.get(), 1);
            focus.focus(w, app);
            w.press("enter", app);
            assert_eq!(actions.get(), 2);
            let before = w.find("normal").bounds();
            app.set_reduce_motion(true);
            w.press("space", app);
            assert_eq!(actions.get(), 3);
            assert_eq!(w.find("normal").bounds(), before);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn enter_in_a_question_presses_the_button_that_has_the_focus(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            super::init(cx);
        });
        let said_yes = Rc::new(Cell::new(0));
        let window = cx.open_window(size(px(600.), px(400.)), |window, cx| {
            let view = cx.new(|cx| Harness {
                actions: Rc::default(),
                focus: cx.focus_handle(),
            });
            Root::new(view, window, cx)
        });
        for (tabs, yes) in [(0, 0), (1, 1)] {
            cx.update_window(window.into(), |_, w, app| {
                let said_yes = said_yes.clone();
                alert(w, app, move |alert, _, _| {
                    let said_yes = said_yes.clone();
                    alert.title("Delete it?").confirm().on_ok(move |_, _, _| {
                        said_yes.set(said_yes.get() + 1);
                        true
                    })
                });
            })
            .unwrap();
            cx.run_until_parked();
            let mut keys = vec!["tab"; tabs];
            keys.push("enter");
            for key in keys {
                cx.update_window(window.into(), |_, w, app| {
                    w.render_frame(app);
                    assert!(w.has_active_dialog(app));
                    w.press(key, app);
                })
                .unwrap();
                cx.run_until_parked();
            }
            cx.update_window(window.into(), |_, w, app| {
                assert!(!w.has_active_dialog(app));
            })
            .unwrap();
            assert_eq!(said_yes.get(), yes, "after {tabs} tabs");
        }
    }
}
