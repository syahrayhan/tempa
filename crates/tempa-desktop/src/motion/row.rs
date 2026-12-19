//! Background motion for compound controls with app-owned layouts. The
//! original div remains the only hit target, focus target and layout box.

use super::RELEASE;
use gpui_kit::{
    AnyElement, App, Div, ElementId, Hsla, InteractiveElement, Interactivity, IntoElement,
    ParentElement, RenderOnce, Stateful, StatefulInteractiveElement, StyleRefinement, Styled,
    Window,
    base::{
        TestSupportExt as _,
        motion::{Transition, TransitionState},
    },
};

#[derive(Default)]
struct Highlight {
    hovered: bool,
    color: TransitionState<Hsla>,
}

#[derive(IntoElement)]
pub(crate) struct Row {
    id: ElementId,
    inner: Stateful<Div>,
    rest: Hsla,
    hover: Hsla,
    disabled: bool,
}

impl Row {
    pub(crate) fn new(layout: Div, id: impl Into<ElementId>, rest: Hsla, hover: Hsla) -> Self {
        let id = id.into();
        Self {
            inner: layout.id(id.clone()),
            id,
            rest,
            hover,
            disabled: false,
        }
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl Styled for Row {
    fn style(&mut self) -> &mut StyleRefinement {
        self.inner.style()
    }
}

impl ParentElement for Row {
    fn extend(&mut self, children: impl IntoIterator<Item = AnyElement>) {
        self.inner.extend(children);
    }
}

impl InteractiveElement for Row {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.inner.interactivity()
    }
}

impl StatefulInteractiveElement for Row {}

impl RenderOnce for Row {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if self.disabled {
            return self.inner.bg(self.rest).test_support();
        }
        let state = window.use_keyed_state(self.id, cx, |_, _| Highlight::default());
        let highlight = state.read(cx);
        let target = if highlight.hovered {
            self.hover
        } else {
            self.rest
        };
        // Kit retargets from the displayed color, snaps under Reduce Motion,
        // and requests no more frames once the color settles.
        let transition = highlight.color.clone();
        let color = transition
            .sample(target, Transition::new(RELEASE), window, cx)
            .value;
        self.inner
            .bg(color)
            .active(|style| style.opacity(0.88))
            .on_hover(move |inside, _, cx| {
                state.update(cx, |highlight, cx| {
                    if highlight.hovered != *inside {
                        highlight.hovered = *inside;
                        cx.notify();
                    }
                });
            })
            .test_support()
    }
}
