use super::{cancel, current_page, origin, pick};
use crate::browser_view::{BrowserEvent, BrowserView, PageMessage, Phase};
use crate::motion::Button;
use gpui_kit::{
    AnyElement, App, Context, IntoElement, ParentElement as _, Styled as _,
    component::{ActiveTheme as _, Sizable as _, button::ButtonVariants as _, h_flex, v_flex},
    div,
    prelude::FluentBuilder as _,
};
use tempa_core::ThreadId;

#[derive(Default)]
pub(in crate::browser_view) enum ElementPick {
    #[default]
    Idle,
    Waiting {
        request: u64,
        page: url::Url,
    },
    Review {
        page: url::Url,
        text: String,
    },
    NoSelection,
}

impl ElementPick {
    pub(in crate::browser_view) fn complete(
        &mut self,
        request: u64,
        current: Option<url::Url>,
        text: Option<String>,
    ) {
        let Self::Waiting {
            request: expected,
            page,
        } = self
        else {
            return;
        };
        if *expected == request {
            *self = match text {
                Some(text) if current.as_ref() == Some(page) => Self::Review {
                    page: page.clone(),
                    text,
                },
                _ => Self::NoSelection,
            };
        }
    }

    pub(in crate::browser_view) fn stale(&self, current: Option<&url::Url>) -> bool {
        match self {
            Self::Waiting { page, .. } | Self::Review { page, .. } => current != Some(page),
            _ => false,
        }
    }
}

impl BrowserView {
    /// The active thread's Tempa-configured preview scope. A typed address
    /// does not opt a page in, and switching threads clears any pending pick.
    pub(crate) fn set_element_scope(
        &mut self,
        scope: Option<(ThreadId, String)>,
        cx: &mut Context<Self>,
    ) {
        if scope != self.element_scope {
            self.reset_element_pick(cx);
            self.element_scope = scope;
            cx.notify();
        }
    }

    pub(in crate::browser_view) fn reset_element_pick(&mut self, cx: &mut Context<Self>) {
        if let ElementPick::Waiting { request, page } = std::mem::take(&mut self.element_pick)
            && let (Some(native), Some(origin)) = (&self.page, origin(page.as_str()))
        {
            cancel(native.read(cx).raw(), &origin, request);
        }
    }

    pub(in crate::browser_view) fn eligible_element_page(&self, cx: &App) -> Option<url::Url> {
        if !self.shown || self.loading || self.phase != Phase::Showing {
            return None;
        }
        let (_, scope_origin) = self.element_scope.as_ref()?;
        // Check both the requested page and the actual WebKit page. Neither an
        // address edit nor an unreported redirect may arm the picker.
        if origin(self.url.as_deref()?).as_ref() != Some(scope_origin) {
            return None;
        }
        let actual = current_page(self.page.as_ref()?.read(cx).raw())?;
        (origin(actual.as_str()).as_ref() == Some(scope_origin)).then_some(actual)
    }

    fn begin_element_pick(&mut self, cx: &mut Context<Self>) {
        self.reset_element_pick(cx);
        let Some(page) = self.eligible_element_page(cx) else {
            return;
        };
        let Some(native) = &self.page else { return };
        let Some((_, origin)) = &self.element_scope else {
            return;
        };
        self.element_request = self.element_request.wrapping_add(1);
        let request = self.element_request;
        let messages = self.messages.clone();
        if pick(native.read(cx).raw(), origin, request, move |text| {
            let _ = messages.try_send(PageMessage::ElementPicked { request, text });
        }) {
            self.element_pick = ElementPick::Waiting { request, page };
            let _ = native.read(cx).raw().focus();
        } else {
            self.element_pick = ElementPick::NoSelection;
        }
        cx.notify();
    }

    fn insert_element_pick(&mut self, cx: &mut Context<Self>) {
        if let ElementPick::Review { page, text } = std::mem::take(&mut self.element_pick)
            && Some(page) == self.eligible_element_page(cx)
            && let Some((thread, origin)) = &self.element_scope
        {
            cx.emit(BrowserEvent::InsertElementContext {
                thread: thread.clone(),
                origin: origin.clone(),
                text,
            });
        }
        cx.notify();
    }

    pub(in crate::browser_view) fn render_element_picker(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let page = self.eligible_element_page(cx)?;
        let review = match &self.element_pick {
            ElementPick::Review { page: picked, text } if &page == picked => Some(text),
            _ => None,
        };
        let status = match &self.element_pick {
            ElementPick::Waiting { page: picked, .. } if &page == picked => {
                "Click an element in the preview, or press Escape to cancel."
            }
            ElementPick::Review { .. } if review.is_some() => {
                "Review the structure below. This won't send a message."
            }
            ElementPick::NoSelection => {
                "No element picked. Only elements outside editable fields and frames are supported."
            }
            _ => "Share element structure, without page text or form data.",
        };
        Some(
            v_flex()
                .min_w_0()
                .gap_1()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(div().min_w_0().text_xs().child(status))
                .when_some(review, |this, text| {
                    this.child(
                        div()
                            .min_w_0()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(text.clone()),
                    )
                })
                .child(
                    h_flex()
                        .gap_1()
                        .when(review.is_some(), |this| {
                            this.child(
                                Button::new("browser-element-insert")
                                    .primary()
                                    .xsmall()
                                    .label("Insert in chat draft")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.insert_element_pick(cx)),
                                    ),
                            )
                        })
                        .when(
                            !matches!(self.element_pick, ElementPick::Waiting { .. }),
                            |this| {
                                this.child(
                                    Button::new("browser-element-pick")
                                        .outline()
                                        .xsmall()
                                        .label(if review.is_some() {
                                            "Pick another"
                                        } else {
                                            "Pick element"
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.begin_element_pick(cx)
                                        })),
                                )
                            },
                        )
                        .when(
                            matches!(
                                self.element_pick,
                                ElementPick::Waiting { .. } | ElementPick::Review { .. }
                            ),
                            |this| {
                                this.child(
                                    Button::new("browser-element-cancel")
                                        .ghost()
                                        .xsmall()
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.reset_element_pick(cx);
                                            cx.notify();
                                        })),
                                )
                            },
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_context_only_reviews_current_request_and_exact_page() {
        let page = url::Url::parse("http://localhost:4000/a").unwrap();
        let mut state = ElementPick::Waiting {
            request: 2,
            page: page.clone(),
        };
        state.complete(1, Some(page.clone()), Some("stale ticket".into()));
        assert!(matches!(state, ElementPick::Waiting { request: 2, .. }));
        state.complete(2, Some(page.join("/b").unwrap()), Some("stale page".into()));
        assert!(matches!(state, ElementPick::NoSelection));
        state.complete(2, Some(page.clone()), Some("duplicate callback".into()));
        assert!(matches!(state, ElementPick::NoSelection));
        state = ElementPick::Waiting {
            request: 3,
            page: page.clone(),
        };
        state.complete(3, Some(page.clone()), Some("current pick".into()));
        assert!(matches!(&state, ElementPick::Review { text, .. } if text == "current pick"));
        assert!(state.stale(Some(&page.join("#changed").unwrap())));
        assert!(!state.stale(Some(&page)));
        state = ElementPick::Idle;
        state.complete(3, Some(page), Some("late after cancel".into()));
        assert!(matches!(state, ElementPick::Idle));
    }
}
