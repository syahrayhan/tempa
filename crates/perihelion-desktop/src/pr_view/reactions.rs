//! Reaction pills and the picker under an issue's text and under each comment.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, button::ButtonVariants as _,
    h_flex, popover::Popover,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, IntoElement as _, ParentElement as _, SharedString, Styled as _, px,
};
use perihelion_git::{Reaction, ReactionCount};

use crate::motion::Button;

type Toggle = Rc<dyn Fn(Reaction, bool, &mut App)>;

/// `on_react` gets the reaction and whether it is to be added. `of` tells the bars apart.
pub(super) fn reaction_bar(
    of: SharedString,
    reactions: &[ReactionCount],
    busy: bool,
    on_react: impl Fn(Reaction, bool, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let on_react: Toggle = Rc::new(on_react);
    let theme = cx.theme();
    let (muted, primary) = (theme.muted_foreground, theme.primary);
    let pill = move |id: String| {
        (Button::new(SharedString::from(id)).outline().xsmall())
            .h(px(24.))
            .rounded_full()
            .text_color(muted)
            .disabled(busy)
    };
    let pills = reactions.iter().map(|each| {
        let (content, mine, count) = (each.content, each.mine, each.count);
        let on_react = on_react.clone();
        pill(format!("react-{of}-{}", content.name()))
            .px_2()
            .label(format!("{} {count}", content.emoji()))
            .accessibility_label(format!("{}, {count}", content.name()))
            .tooltip(content.name())
            .selected(mine)
            .when(mine, |this| {
                this.border_color(primary.opacity(0.6))
                    .bg(primary.opacity(0.1))
                    .text_color(theme.foreground)
            })
            .on_click(move |_, _, cx| on_react(content, !mine, cx))
    });
    let pills: Vec<Button> = pills.collect();
    let mine: Vec<Reaction> = reactions
        .iter()
        .filter(|each| each.mine)
        .map(|each| each.content)
        .collect();
    let picker = Popover::new(SharedString::from(format!("react-{of}-picker")))
        .anchor(Anchor::BottomLeft)
        .p_1()
        .trigger(
            pill(format!("react-{of}"))
                .w(px(28.))
                .p_0()
                .icon(IconName::FaceSlightlySmilingPlus)
                .accessibility_label("Add a reaction")
                .tooltip("Add a reaction"),
        )
        .content(move |_, _, cx| {
            let popover = cx.entity();
            h_flex()
                .gap_0p5()
                .children(Reaction::ALL.into_iter().map(|content| {
                    let (on_react, popover) = (on_react.clone(), popover.clone());
                    let held = mine.contains(&content);
                    Button::new(content.name())
                        .ghost()
                        .size(px(28.))
                        .p_0()
                        .label(content.emoji())
                        .accessibility_label(content.name())
                        .tooltip(content.name())
                        .selected(held)
                        .on_click(move |_, window, cx| {
                            popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                            on_react(content, !held, cx);
                        })
                }))
                .into_any_element()
        });
    h_flex()
        .flex_wrap()
        .gap_1()
        .children(pills)
        .child(picker)
        .into_any_element()
}
