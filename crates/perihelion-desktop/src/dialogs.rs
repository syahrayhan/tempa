//! Questions and forms as T3 Code draws them: a large title, what it is about below, and the
//! buttons in a bar along the bottom edge. The kit hosts them: layer, focus, Escape, motion.

use gpui_kit::{
    AnyElement, App, ClickEvent, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, RenderOnce, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window,
    base::{
        TestSupportExt as _,
        actions::{Cancel, Confirm},
    },
    component::{
        ActiveTheme as _, WindowExt as _,
        button::{ButtonVariant, ButtonVariants as _},
        dialog::{AlertDialog, Dialog, DialogEntrance, DialogId},
        h_flex, v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, relative,
};

use crate::motion::Button;
use crate::theme;

/// T3 Code's `max-w-lg`.
const WIDTH: Pixels = px(512.);
const PADDING: Pixels = px(24.);

/// Asks a question, over everything. A stationary fade keeps its buttons from moving.
pub(crate) fn alert(
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(Question, &mut Window, &mut App) -> Question + 'static,
) -> DialogId {
    window.open_alert_dialog(cx, move |alert, window, cx| {
        build(Question::new(alert), window, cx).into_alert(window, cx)
    })
}

/// What [`alert`] shows.
pub(crate) struct Question {
    host: AlertDialog,
    title: SharedString,
    description: Option<SharedString>,
    details: Vec<AnyElement>,
    /// In place of the two buttons.
    footer: Option<AnyElement>,
    cancels: bool,
    ok_text: SharedString,
    ok_variant: ButtonVariant,
    cancel_text: SharedString,
}

impl Question {
    fn new(host: AlertDialog) -> Self {
        Self {
            host,
            title: SharedString::default(),
            description: None,
            details: Vec::new(),
            footer: None,
            cancels: false,
            ok_text: "OK".into(),
            ok_variant: ButtonVariant::Primary,
            cancel_text: "Cancel".into(),
        }
    }

    pub(crate) fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = title.into();
        self
    }

    pub(crate) fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    /// Below the description.
    pub(crate) fn detail(mut self, detail: impl IntoElement) -> Self {
        self.details
            .push(div().text_sm().child(detail).into_any_element());
        self
    }

    pub(crate) fn footer(mut self, buttons: impl IntoElement) -> Self {
        self.footer = Some(buttons.into_any_element());
        self
    }

    /// It can be answered with no.
    pub(crate) fn confirm(mut self) -> Self {
        self.cancels = true;
        self
    }

    pub(crate) fn ok_text(mut self, text: impl Into<SharedString>) -> Self {
        self.ok_text = text.into();
        self
    }

    pub(crate) fn ok_variant(mut self, variant: ButtonVariant) -> Self {
        self.ok_variant = variant;
        self
    }

    pub(crate) fn cancel_text(mut self, text: impl Into<SharedString>) -> Self {
        self.cancel_text = text.into();
        self
    }

    /// `false` keeps the question on screen.
    pub(crate) fn on_ok(
        mut self,
        act: impl Fn(&ClickEvent, &mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.host = self.host.on_ok(act);
        self
    }

    /// `false` keeps the question on screen.
    pub(crate) fn on_cancel(
        mut self,
        act: impl Fn(&ClickEvent, &mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.host = self.host.on_cancel(act);
        self
    }

    fn into_alert(self, window: &mut Window, cx: &mut App) -> AlertDialog {
        let room = window.viewport_size().height * 0.6;
        // The kit takes a dialog's name from its own title, which has one size only.
        let body = v_flex()
            .id("question")
            .test_support()
            .role(Role::Group)
            .aria_label(self.title.clone())
            .when_some(self.description.clone(), |body, text| {
                body.aria_description(text)
            })
            .p(PADDING)
            .gap_2()
            .child(heading(self.title.clone()))
            .when_some(self.description.clone(), |body, text| {
                body.child(
                    div()
                        .id("question-text")
                        .max_h(px(384.).min(room))
                        .overflow_y_scroll()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text),
                )
            })
            .children(self.details);
        let buttons = self.footer.unwrap_or_else(|| {
            Answers {
                ok: (self.ok_text, self.ok_variant),
                cancel: self.cancels.then_some(self.cancel_text),
            }
            .into_any_element()
        });
        self.host
            .entrance(DialogEntrance::Fade)
            .centered()
            .width(WIDTH)
            .p_0()
            .gap_0()
            .border_color(theme::dialog_line(cx))
            .child(body)
            .footer(named(footer(cx), self.title, self.description).child(buttons))
    }
}

/// Opens a form in the same frame.
pub(crate) fn form(
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(Form, &mut Window, &mut App) -> Form + 'static,
) -> DialogId {
    window.open_dialog(cx, move |dialog, window, cx| {
        build(Form::new(dialog), window, cx).into_dialog(window, cx)
    })
}

/// What [`form`] shows. Its body scrolls when the window is low; the title and the
/// buttons stay.
pub(crate) struct Form {
    host: Dialog,
    title: SharedString,
    description: Option<SharedString>,
    width: Pixels,
    body: Vec<AnyElement>,
    footer: Option<AnyElement>,
    bare: bool,
}

impl Form {
    fn new(host: Dialog) -> Self {
        Self {
            host,
            title: SharedString::default(),
            description: None,
            width: WIDTH,
            body: Vec::new(),
            footer: None,
            bare: false,
        }
    }

    pub(crate) fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = title.into();
        self
    }

    /// One or two sentences below the title.
    pub(crate) fn description(mut self, text: impl Into<SharedString>) -> Self {
        self.description = Some(text.into());
        self
    }

    /// The most it takes; a narrow window makes it narrower.
    pub(crate) fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    pub(crate) fn child(mut self, body: impl IntoElement) -> Self {
        self.body.push(body.into_any_element());
        self
    }

    /// The buttons, the main one last.
    pub(crate) fn footer(mut self, buttons: impl IntoElement) -> Self {
        self.footer = Some(buttons.into_any_element());
        self
    }

    /// The buttons stand on the dialog itself, without the bar.
    pub(crate) fn bare_footer(mut self, buttons: impl IntoElement) -> Self {
        self.bare = true;
        self.footer(buttons)
    }

    pub(crate) fn on_close(
        mut self,
        act: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.host = self.host.on_close(act);
        self
    }

    fn into_dialog(self, window: &Window, cx: &App) -> Dialog {
        let width = self.width.min(window.viewport_size().width - px(32.));
        self.host
            .centered()
            .w(width)
            .p_0()
            .gap_0()
            .border_color(theme::dialog_line(cx))
            // Enter in a field would close the form and drop what it holds; its own buttons
            // and fields say when it is done.
            .on_ok(|_, _, _| false)
            .title(
                v_flex()
                    .p(PADDING)
                    // The close button stands there.
                    .pr(PADDING * 2.)
                    // The kit adds 8 px more.
                    .pb_1()
                    .gap_2()
                    .child(heading(self.title.clone()))
                    .children(self.description.clone().map(|text| {
                        div()
                            .text_sm()
                            .font_weight(FontWeight::NORMAL)
                            .line_height(relative(1.43))
                            .text_color(cx.theme().muted_foreground)
                            .child(text)
                    })),
            )
            .child(
                named(
                    div()
                        .px(PADDING)
                        .pt_1()
                        .pb(if self.bare { px(4.) } else { PADDING }),
                    self.title.clone(),
                    self.description.clone(),
                )
                .id("form")
                .children(self.body),
            )
            .when_some(self.footer, |dialog, buttons| {
                let bar = if self.bare {
                    div().px(PADDING).py_4()
                } else {
                    footer(cx)
                };
                dialog.footer(
                    named(bar, self.title, self.description)
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap_2()
                        .child(buttons),
                )
            })
    }
}

/// The two buttons of a question.
#[derive(IntoElement)]
struct Answers {
    ok: (SharedString, ButtonVariant),
    cancel: Option<SharedString>,
}

impl RenderOnce for Answers {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Made here, below the dialog's own id, so each open question has its own.
        let host = window
            .use_keyed_state("question-buttons", cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let (ok, variant) = self.ok;
        h_flex()
            .flex_wrap()
            .justify_end()
            .gap_2()
            // Never focused: it tells the buttons which dialog they stand in.
            .child(div().absolute().size_0().track_focus(&host))
            .children(
                self.cancel
                    .map(|label| answer("cancel", label, &host, Cancel).outline()),
            )
            .child(answer("ok", ok, &host, Confirm { secondary: false }).with_variant(variant))
    }
}

/// A button that does what Enter or Escape would do in the dialog `host` stands in.
fn answer(
    id: &'static str,
    label: SharedString,
    host: &FocusHandle,
    action: impl gpui_kit::Action + Clone,
) -> Button {
    let host = host.clone();
    Button::new(id)
        .label(label)
        .on_click(move |_, window, cx| host.dispatch_action(&action, window, cx))
}

/// The kit names a dialog from its own title only, which has one size. So each part that
/// can hold the focus says what the dialog is about.
fn named(
    part: gpui_kit::Div,
    title: SharedString,
    description: Option<SharedString>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    part.id("dialog-part")
        .role(Role::Group)
        .aria_label(title)
        .when_some(description, |part, text| part.aria_description(text))
}

/// A dialog's title.
fn heading(title: SharedString) -> impl IntoElement {
    div()
        .text_xl()
        .font_weight(FontWeight::SEMIBOLD)
        .line_height(relative(1.375))
        .child(title)
}

/// Why the form was refused, above its buttons, where it is in sight at any scroll position.
pub(crate) fn form_error(
    error: Option<impl Into<SharedString>>,
    cx: &App,
) -> Option<impl IntoElement> {
    let error = error?.into();
    Some(
        div()
            .id("form-error")
            .w_full()
            .max_h(px(96.))
            .overflow_y_scroll()
            .text_sm()
            .text_color(cx.theme().danger)
            .child(error),
    )
}

/// The bar along the bottom of a dialog, for its buttons.
fn footer(cx: &App) -> gpui_kit::Div {
    div()
        .px(PADDING)
        .py_4()
        .border_t_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted.opacity(0.72))
        // Inside the dialog's border.
        .rounded_b(cx.theme().radius_lg - px(1.))
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Context, Render, TestAppContext, base::Root, size,
        test::TestWindowExt as _,
    };

    use super::*;

    struct Page;

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    fn window(height: f32, cx: &mut TestAppContext) -> AnyWindowHandle {
        cx.update(gpui_kit::init);
        cx.open_window(size(px(820.), px(height)), |window, cx| {
            Root::new(cx.new(|_| Page), window, cx)
        })
        .into()
    }

    #[gpui_kit::test]
    fn the_buttons_of_a_long_form_stay_in_a_low_window(cx: &mut TestAppContext) {
        let window = window(400., cx);
        cx.update_window(window, |_, window, app| {
            form(window, app, |form, _, _| {
                form.title("Long")
                    .child(div().h(px(2000.)))
                    .footer(Button::new("save").label("Save"))
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            let (surface, save) = (window.find("surface"), window.find("save"));
            assert!(surface.bounds().bottom() <= px(400.));
            assert!(save.bounds().bottom() < surface.bounds().bottom());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_press_answers_the_question_it_is_in(cx: &mut TestAppContext) {
        let window = window(700., cx);
        let said: Rc<RefCell<Vec<&str>>> = Rc::default();
        // The lower one is taller, so its buttons show below the upper one.
        for (name, tall) in [("under", 300.), ("over", 0.)] {
            let said = said.clone();
            cx.update_window(window, |_, window, app| {
                alert(window, app, move |question, _, _| {
                    let (yes, no) = (said.clone(), said.clone());
                    question
                        .title(name)
                        .confirm()
                        .detail(div().h(px(tall)))
                        .on_ok(move |_, _, _| {
                            yes.borrow_mut().push(name);
                            true
                        })
                        .on_cancel(move |_, _, _| {
                            no.borrow_mut().push("no");
                            true
                        })
                });
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        }
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.press("escape", app);
            window.render_frame(app);
            // The upper one may still be fading.
            let lower = (window.find_all("ok").into_iter())
                .map(|ok| ok.bounds().center())
                .max_by_key(|at| at.y)
                .unwrap();
            window.drag(lower, lower, app);
        })
        .unwrap();
        assert_eq!(*said.borrow(), ["no", "under"]);
    }
}
