//! Reaction pills and the picker under an issue's text and under each comment.

use std::rc::Rc;

use gpui_kit::component::{
    Disableable as _, Selectable as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::{
    Anchor, AnyElement, App, IntoElement as _, ParentElement as _, SharedString, Styled as _,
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
) -> AnyElement {
    let on_react: Toggle = Rc::new(on_react);
    let pills = reactions.iter().map(|each| {
        let (content, mine, count) = (each.content, each.mine, each.count);
        let on_react = on_react.clone();
        Button::new(SharedString::from(format!("react-{of}-{}", content.name())))
            .outline()
            .xsmall()
            .label(format!("{} {count}", content.emoji()))
            .accessibility_label(format!("{}, {count}", content.name()))
            .selected(mine)
            .disabled(busy)
            .on_click(move |_, _, cx| on_react(content, !mine, cx))
    });
    let pills: Vec<Button> = pills.collect();
    let mine: Vec<Reaction> = reactions
        .iter()
        .filter(|each| each.mine)
        .map(|each| each.content)
        .collect();
    let picker = Button::new(SharedString::from(format!("react-{of}")))
        .ghost()
        .xsmall()
        .label("React")
        .accessibility_label("Add a reaction")
        .disabled(busy)
        .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
            Reaction::ALL.into_iter().fold(menu, |menu, content| {
                let (on_react, held) = (on_react.clone(), mine.contains(&content));
                menu.item(
                    PopupMenuItem::new(format!("{} {}", content.emoji(), content.name()))
                        .checked(held)
                        .on_click(move |_, _, cx| on_react(content, !held, cx)),
                )
            })
        });
    h_flex()
        .flex_wrap()
        .gap_1()
        .children(pills)
        .child(picker)
        .into_any_element()
}
