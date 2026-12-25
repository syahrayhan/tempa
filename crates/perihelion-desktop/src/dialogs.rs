//! Questions and forms as T3 Code draws them: a large title, what it is about below, and the
//! buttons in a bar along the bottom edge. The kit hosts them: layer, focus, Escape, motion.

use gpui_kit::{
    AnyElement, App, ClickEvent, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window,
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
            .child(heading(self.title))
            .when_some(self.description, |body, text| {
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
            let host = window
                .use_keyed_state("question-buttons", cx, |_, cx| cx.focus_handle())
                .read(cx)
                .clone();
            h_flex()
                .flex_wrap()
                .justify_end()
                .gap_2()
                // Never focused: it tells the buttons which dialog they stand in.
                .child(div().absolute().size_0().track_focus(&host))
                .when(self.cancels, |row| {
                    row.child(answer("cancel", self.cancel_text, &host, Cancel).outline())
                })
                .child(
                    answer("ok", self.ok_text, &host, Confirm { secondary: false })
                        .with_variant(self.ok_variant),
                )
                .into_any_element()
        });
        self.host
            .entrance(DialogEntrance::Fade)
            .centered()
            .width(WIDTH)
            .p_0()
            .gap_0()
            .border_color(theme::palette(cx).outline)
            .child(body)
            .footer(footer(cx).child(buttons))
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

/// What [`form`] shows. Its body scrolls when the window is low, the footer stays.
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
            .border_color(theme::palette(cx).outline)
            .child(
                v_flex()
                    .id("form")
                    .role(Role::Group)
                    .aria_label(self.title.clone())
                    .when_some(self.description.clone(), |body, text| {
                        body.aria_description(text)
                    })
                    .child(
                        v_flex()
                            .p(PADDING)
                            // The close button stands there.
                            .pr(PADDING * 2.)
                            .pb_3()
                            .gap_2()
                            .child(heading(self.title))
                            .children(self.description.map(|text| {
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text)
                            })),
                    )
                    .child(div().px(PADDING).pt_1().pb(PADDING).children(self.body)),
            )
            .when_some(self.footer, |dialog, buttons| {
                let bar = if self.bare {
                    div().px(PADDING).py_4()
                } else {
                    footer(cx)
                };
                dialog.footer(bar.flex().flex_wrap().justify_end().gap_2().child(buttons))
            })
    }
}

/// [`footer`] for a view that draws its own buttons at the end of a [`form`]'s body: it goes
/// out to the dialog's edges.
pub(crate) fn form_footer(cx: &App) -> gpui_kit::Div {
    footer(cx)
        .flex()
        .flex_wrap()
        .justify_end()
        .gap_2()
        .mx(-PADDING)
        .mb(-PADDING)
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

/// A dialog's title.
fn heading(title: SharedString) -> impl IntoElement {
    div()
        .text_xl()
        .font_weight(FontWeight::SEMIBOLD)
        .line_height(relative(1.375))
        .child(title)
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
