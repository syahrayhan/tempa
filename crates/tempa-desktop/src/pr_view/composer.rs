//! The round button at the bottom of the column and the comment box it opens.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    popover::Popover,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Styled as _,
    Window, div, prelude::FluentBuilder as _, px,
};
use tempa_git::{PrAction, PrDetail, PrState};

use super::{Load, PrView};
use crate::motion::Button;

impl PrView {
    /// The comment box of pull request `number`. Each has its own, so that typed text can never
    /// be posted to another one.
    pub(super) fn composer(
        &mut self,
        number: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        if let Some(input) = self.composers.get(&number) {
            return input.clone();
        }
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 10)
                .placeholder("Leave a comment")
        });
        cx.subscribe(&input, move |this, _, event: &InputEvent, cx| {
            match event {
                InputEvent::PressEnter {
                    secondary: true, ..
                } => this.post(number, None, cx),
                // The buttons are enabled by what is typed.
                InputEvent::Change => cx.notify(),
                _ => {}
            }
        })
        .detach();
        self.composers.insert(number, input.clone());
        input
    }

    /// Posts what is typed for `number`, then closes or reopens it when asked.
    pub(super) fn post(&mut self, number: u64, then: Option<PrAction>, cx: &mut Context<Self>) {
        if self.shown_number() != Some(number) {
            return;
        }
        let Some(input) = self.composers.get(&number) else {
            return;
        };
        let body = input.read(cx).value().trim().to_string();
        if body.is_empty() {
            return;
        }
        self.run_all(
            [PrAction::Comment(body)].into_iter().chain(then).collect(),
            cx,
        );
    }

    pub(super) fn render_composer(
        &mut self,
        detail: &PrDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let number = detail.info.number;
        self.composer(number, window, cx);
        let owner = cx.entity();
        div()
            .absolute()
            .right_4()
            .bottom_3()
            .child(
                Popover::new("pr-composer")
                    .anchor(gpui_kit::Anchor::BottomRight)
                    .open(self.reading.composer_open)
                    .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                        this.reading.composer_open = *open;
                        this.confirm.disarm();
                        cx.notify();
                    }))
                    .trigger(
                        Button::new("pr-compose")
                            .outline()
                            .size(px(36.))
                            .rounded_full()
                            .bg(cx.theme().background)
                            .shadow_md()
                            .icon(IconName::MessageSquare)
                            .accessibility_label("Comment on pull request")
                            .tooltip("Comment on pull request"),
                    )
                    .content(move |_, _, cx| {
                        owner.update(cx, |this, cx| this.composer_box(number, cx))
                    }),
            )
            .into_any_element()
    }

    fn composer_box(&mut self, number: u64, cx: &mut Context<Self>) -> AnyElement {
        let detail = match &self.detail {
            Load::Ready(detail) if detail.info.number == number => detail,
            _ => return div().into_any_element(),
        };
        let Some(input) = self.composers.get(&number).cloned() else {
            return div().into_any_element();
        };
        let own = !detail.viewer.is_empty() && detail.viewer == detail.author;
        let change = detail.can_write || own;
        let state = detail.state;
        let empty = input.read(cx).value().trim().is_empty();
        let busy = self.busy();
        let posting = matches!(
            self.pending,
            Some((of, PrAction::Comment(_))) if of == number
        );
        let error = self
            .status
            .clone()
            .filter(|(about, is_error, _)| *about == Some(number) && *is_error)
            .map(|(_, _, text)| text);

        let close_key = ("pr-comment-close", Some(PrAction::Close));
        let armed = self.armed(&close_key);
        let toggle = match state {
            PrState::Open | PrState::Draft if change => {
                let button = Button::new("pr-comment-close")
                    .outline()
                    .xsmall()
                    .text_color(cx.theme().danger)
                    .label(if armed {
                        "Confirm close?"
                    } else {
                        "Close with comment"
                    })
                    .disabled(busy || empty)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.press(close_key.clone(), cx) {
                            this.post(number, Some(PrAction::Close), cx);
                        }
                    }));
                Some(self.disarm_outside(button, armed, cx))
            }
            PrState::Closed if change => {
                let key = ("pr-comment-reopen", Some(PrAction::Reopen));
                let armed = self.armed(&key);
                let button = Button::new("pr-comment-reopen")
                    .outline()
                    .xsmall()
                    .label(if armed {
                        "Confirm reopen?"
                    } else {
                        "Reopen with comment"
                    })
                    .disabled(busy || empty)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.press_once(key.clone(), cx) {
                            this.post(number, Some(PrAction::Reopen), cx)
                        }
                    }));
                Some(self.disarm_outside(button, armed, cx))
            }
            _ => None,
        };
        v_flex()
            .w(px(300.))
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child("Comment on pull request"),
                    )
                    .child(
                        Button::new("pr-composer-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .accessibility_label("Close composer")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reading.composer_open = false;
                                this.confirm.disarm();
                                cx.notify();
                            })),
                    ),
            )
            // Locked while posting because success clears the draft.
            .child(Textarea::new(&input).readonly(posting))
            .when_some(error, |this, error| {
                this.child(div().text_xs().text_color(cx.theme().danger).child(error))
            })
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .justify_end()
                    .children(toggle)
                    .child(
                        Button::new("pr-comment")
                            .primary()
                            .xsmall()
                            .label(if posting { "Posting..." } else { "Comment" })
                            .loading(posting)
                            .disabled(busy || empty)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.post(number, None, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }
}
