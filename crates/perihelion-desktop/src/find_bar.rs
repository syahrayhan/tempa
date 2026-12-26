//! Search fields as T3 Code draws them: the bar that floats at the top right of what it
//! searches, and the field at the top of a menu.

use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, App, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Icon, Sizable as _, h_flex,
        input::{Input, InputState},
    },
    div, px,
};

use crate::{motion::Button, theme};

/// The room it takes above whatever stands in the same corner.
pub(crate) const HEIGHT: Pixels = px(36.);
pub(crate) const GAP: Pixels = px(12.);

/// `inset` is its distance from the corner. `count` is empty while nothing is searched; `none` when nothing was found. The buttons
/// are previous, next and close.
pub(crate) fn find_bar(
    label: &'static str,
    input: &Entity<InputState>,
    (count, none): (SharedString, bool),
    buttons: [Button; 3],
    inset: Pixels,
    cx: &App,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let bar = h_flex()
        .id("find-bar")
        .test_support()
        .role(Role::Search)
        .aria_label(label)
        // Presses and scrolls stay on it.
        .occlude()
        .w(px(280.))
        .max_w_full()
        .h(HEIGHT)
        .pr_1()
        .gap_0p5()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().foreground.opacity(0.18))
        .bg(cx.theme().popover)
        .child(
            div().flex_1().min_w_0().child(
                Input::new(input)
                    .id("find-input")
                    .small()
                    .appearance(false)
                    .aria_label(label)
                    .pl(px(15.)),
            ),
        )
        .child(
            div()
                .flex_none()
                .min_w(px(40.))
                .text_center()
                .text_xs()
                .text_color(if none { cx.theme().danger } else { muted })
                .child(count),
        )
        .children(buttons.map(|button| button.rounded(theme::layout::radius_pill())));
    div()
        .absolute()
        .top(inset)
        .left(inset)
        .right(inset)
        .flex()
        .justify_end()
        .child(bar)
        .with_animation(
            "find-bar-enter",
            Animation::new(Duration::from_millis(150)).with_easing(gpui_kit::ease_out_quint()),
            |bar, shown| bar.opacity(shown),
        )
}

/// The field at the top of a menu: an icon, the text and a line below.
pub(crate) fn menu_search(input: &Entity<InputState>, cx: &App) -> gpui_kit::Div {
    div().flex_none().px_3().pt_2p5().child(
        div()
            .h(px(33.))
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.7))
            .child(
                Input::new(input).small().appearance(false).px_0().prefix(
                    Icon::new(IconName::Search)
                        .size_4()
                        .text_color(cx.theme().muted_foreground.opacity(0.55)),
                ),
            ),
    )
}
