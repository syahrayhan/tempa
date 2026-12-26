//! T3 Code's condition builder ("When") of the Keybindings page, and what warns
//! about a key or a condition. The text field holds the condition; the visual
//! editor below it writes the same text.

use super::*;
use crate::keybindings::{self, Shortcut};
use gpui_kit::Entity;
use gpui_kit::base::{Disableable as _, TestSupportExt as _};
use gpui_kit::component::tooltip::Tooltip;
use perihelion_engine::{When, WhenEdit};

pub(super) const UNREADABLE: &str = "Use variables with !, &&, ||, and parentheses.";

/// What a condition typed in the field comes to.
pub(super) fn typed_condition(text: &str) -> Result<Option<When>, &'static str> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    When::parse(text).map(Some).ok_or(UNREADABLE)
}

fn names() -> Vec<&'static str> {
    let mut names = [keybindings::FOCUS_NAMES, keybindings::STATE_NAMES].concat();
    names.extend(["true", "false"]);
    names
}

/// The names of `when` that nothing here ever says.
pub(super) fn unknown_names(when: &When) -> Vec<String> {
    let known = names();
    let mut unknown: Vec<String> = Vec::new();
    for (name, _) in when.names() {
        if !known.contains(&name) && !unknown.iter().any(|seen| seen == name) {
            unknown.push(name.to_owned());
        }
    }
    unknown
}

/// The other commands that `chord` with `when` would run, or be run by, as T3 Code
/// compares them: a condition that always holds meets every other.
pub(super) fn clashes(
    bound: &[keybindings::Bound],
    item: Option<Shortcut>,
    chord: &str,
    when: Option<&When>,
) -> Vec<&'static str> {
    let text = |when: Option<&When>| when.map(When::to_string).unwrap_or_default();
    let meets = |a: &str, b: &str| {
        let always = |it: &str| it.is_empty() || it == "true";
        a != "false" && b != "false" && (always(a) || always(b) || a == b)
    };
    let mine = text(when);
    let mut found: Vec<&str> = (bound.iter())
        .filter(|other| {
            !other.extra
                && item.is_none_or(|item| {
                    other.item.id != item.id && !(other.item.sends() && item.sends())
                })
                && other.chord == chord
        })
        .filter(|other| {
            let theirs = match other.rule {
                Some(rule) => text(rule.when.as_ref()),
                None => text(other.item.default_when().as_ref()),
            };
            meets(&mine, &theirs)
        })
        .map(|other| other.item.label)
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

pub(super) fn clash_text(others: &[&str]) -> String {
    let listed = others[..others.len().min(3)].join(", ");
    let more = if others.len() > 3 { ", and more" } else { "" };
    format!(
        "Conflicts with {listed}{more}. The most recent matching binding wins when both \
         conditions can apply."
    )
}

/// A warning sign whose tooltip says what is wrong.
pub(super) fn warning(id: impl Into<SharedString>, label: String, cx: &App) -> AnyElement {
    let said = SharedString::from(label);
    div()
        .id(id.into())
        .test_support()
        .size_5()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .text_color(cx.theme().warning)
        .aria_label(said.clone())
        .tooltip(move |window, cx| Tooltip::new(said.clone()).build(window, cx))
        .child(Icon::new(IconName::TriangleAlert).size_3p5())
        .into_any_element()
}

pub(super) fn unknown_warning(
    id: impl Into<SharedString>,
    unknown: &[String],
    cx: &App,
) -> Option<AnyElement> {
    let which = match unknown {
        [] => return None,
        [one] => format!("Unknown condition: {one}"),
        many => format!("Unknown conditions: {}", many.join(", ")),
    };
    let said = format!(
        "{which}. Perihelion does not recognize this condition yet. It can still be saved, but it \
         may not match unless the runtime provides it."
    );
    Some(warning(id, said, cx))
}

/// Puts `edit` to the part at `path` into the field. An empty condition is added to
/// as T3 Code adds to "Always".
fn change(
    field: &Entity<InputState>,
    path: &[usize],
    edit: &WhenEdit,
    window: &mut Window,
    cx: &mut App,
) {
    let Ok(now) = typed_condition(field.read(cx).value().as_ref()) else {
        return;
    };
    let next = match now {
        Some(when) => when.edit(path, edit),
        None => match edit {
            WhenEdit::AddGroup => Some(When::new_condition())
                .and_then(|first| first.edit(&[], &WhenEdit::AddGroup))
                .and_then(|both| both.edit(&[0], &WhenEdit::Remove)),
            _ => Some(When::new_condition()),
        },
    };
    let text = next.map(|when| when.to_string()).unwrap_or_default();
    field.update(cx, |state, cx| {
        state.set_value(text, window, cx);
        cx.emit(InputEvent::Change);
    });
}

fn action(id: String, field: &Entity<InputState>, path: Vec<usize>, edit: WhenEdit) -> Button {
    let field = field.clone();
    Button::new(SharedString::from(id))
        .small()
        .outline()
        .on_click(move |_, window, cx| change(&field, &path, &edit, window, cx))
}

/// The "Condition" and "Group" buttons of one group.
fn adders(id: &str, field: &Entity<InputState>, path: &[usize], off: bool) -> [Button; 2] {
    [
        ("condition", "Condition", WhenEdit::AddCondition),
        ("group", "Group", WhenEdit::AddGroup),
    ]
    .map(|(name, label, edit)| {
        action(format!("{id}-add-{name}"), field, path.to_vec(), edit)
            .icon(IconName::Plus)
            .label(label)
            .disabled(off)
    })
}

/// One part of the condition and what it holds. `inside_not` parts cannot be removed
/// on their own, as in T3 Code.
fn part(
    id: &str,
    field: &Entity<InputState>,
    when: &When,
    path: Vec<usize>,
    removable: bool,
    look: &Look,
    cx: &mut App,
) -> AnyElement {
    let at = format!(
        "{id}-{}",
        path.iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join("-")
    );
    let remove = removable.then(|| {
        let label = match when {
            _ if path.is_empty() => "Clear all conditions",
            When::Is(_) => "Remove condition",
            When::Not(inner) if matches!(**inner, When::Is(_)) => "Remove condition",
            _ => "Remove group and its conditions",
        };
        action(
            format!("{at}-remove"),
            field,
            path.clone(),
            WhenEdit::Remove,
        )
        .icon(IconName::Minus)
        .accessibility_label(label)
        .tooltip(label)
    });
    let negate = |name: &str, on: bool| {
        let button = action(format!("{at}-not"), field, path.clone(), WhenEdit::Negate)
            .label("Not")
            .toggled(on)
            .accessibility_label(name.to_owned());
        if on { button.primary() } else { button }
    };
    let condition = match when {
        When::Is(name) => Some((name, false)),
        When::Not(inner) => match &**inner {
            When::Is(name) => Some((name, true)),
            _ => None,
        },
        _ => None,
    };
    if let Some((name, negated)) = condition {
        let shown = name.clone();
        let (field, spot) = (field.clone(), path.clone());
        let pick = Button::new(SharedString::from(format!("{at}-name")))
            .small()
            .outline()
            .label(shown.clone())
            .dropdown_caret(true)
            .accessibility_label(format!("Condition: {shown}"))
            .dropdown_menu(move |mut menu, _, _| {
                let mut listed = names();
                if !listed.contains(&shown.as_str()) {
                    listed.insert(0, shown.as_str());
                }
                for name in listed {
                    let (field, spot, edit) =
                        (field.clone(), spot.clone(), WhenEdit::Name(name.to_owned()));
                    menu = menu.item(
                        PopupMenuItem::new(name.to_owned())
                            .checked(name == shown)
                            .on_click(move |_, window, cx| {
                                change(&field, &spot, &edit, window, cx)
                            }),
                    );
                }
                menu.scrollable(true).max_h(px(288.))
            });
        return h_flex()
            .gap_2()
            .items_center()
            .p_2()
            .border_1()
            .border_color(look.border)
            .rounded(look.radius)
            .child(negate(&format!("Negate {name}"), negated))
            .child(pick)
            .children(unknown_warning(
                format!("{at}-unknown"),
                &unknown_names(when),
                cx,
            ))
            .child(div().flex_1())
            .children(remove)
            .into_any_element();
    }
    let body = v_flex()
        .gap_2()
        .p_2()
        .border_1()
        .border_color(look.border)
        .rounded(look.radius);
    let inner = |parts: Vec<&When>, removable: bool, cx: &mut App| -> Vec<AnyElement> {
        (parts.into_iter().enumerate())
            .map(|(ix, child)| {
                let spot = [path.as_slice(), &[ix]].concat();
                part(id, field, child, spot, removable, look, cx)
            })
            .collect()
    };
    if matches!(when, When::Not(_)) {
        let children = inner(when.parts(), false, cx);
        return body
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(negate("Negate group", true))
                    .child(div().flex_1())
                    .children(remove),
            )
            .child(v_flex().pl_4().gap_2().children(children))
            .into_any_element();
    }
    let or = matches!(when, When::Or(..));
    let operator = {
        let (field, spot) = (field.clone(), path.clone());
        Button::new(SharedString::from(format!("{at}-operator")))
            .small()
            .outline()
            .label(if or { "or" } else { "and" })
            .dropdown_caret(true)
            .accessibility_label("Operator")
            .dropdown_menu(move |mut menu, _, _| {
                for (name, wanted) in [("and", false), ("or", true)] {
                    let (field, spot) = (field.clone(), spot.clone());
                    menu = menu.item(PopupMenuItem::new(name).checked(wanted == or).on_click(
                        move |_, window, cx| {
                            if wanted != or {
                                change(&field, &spot, &WhenEdit::Operator, window, cx);
                            }
                        },
                    ));
                }
                menu
            })
    };
    let children = inner(when.parts(), true, cx);
    body.child(
        h_flex()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(operator)
            .children(adders(&at, field, &path, false))
            .child(div().flex_1())
            .children(remove),
    )
    .child(v_flex().pl_4().gap_2().children(children))
    .into_any_element()
}

/// The whole builder for the condition held by `field`.
pub(super) fn builder(
    id: &str,
    field: &Entity<InputState>,
    look: &Look,
    cx: &mut App,
) -> AnyElement {
    let typed = typed_condition(field.read(cx).value().as_ref());
    let unreadable = typed.is_err();
    let unknown = match &typed {
        Ok(Some(when)) => unknown_names(when),
        _ => Vec::new(),
    };
    let header = h_flex()
        .gap_2()
        .items_center()
        .child(div().flex_1().text_sm().font_medium().child("When"))
        .children(adders(id, field, &[], unreadable));
    let tree = match &typed {
        Err(_) => div()
            .p_3()
            .text_xs()
            .border_1()
            .border_color(cx.theme().danger)
            .rounded(look.radius)
            .text_color(cx.theme().danger)
            .child("Fix the expression above to continue editing visually.")
            .into_any_element(),
        Ok(Some(when)) => part(id, field, when, Vec::new(), true, look, cx),
        Ok(None) => h_flex()
            .gap_2()
            .p_3()
            .border_1()
            .border_dashed()
            .border_color(look.border)
            .rounded(look.radius)
            .children(adders(&format!("{id}-empty"), field, &[], false))
            .into_any_element(),
    };
    v_flex()
        .gap_2()
        .child(header)
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .font_family(look.mono.clone())
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(field).w_full().aria_label("When expression")),
                )
                .children(unknown_warning(format!("{id}-unknown"), &unknown, cx)),
        )
        .when_some(typed.err(), |panel, problem| {
            panel.child(div().text_xs().text_color(cx.theme().danger).child(problem))
        })
        .child(tree)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warnings_name_what_is_wrong() {
        let when = |text: &str| When::parse(text).unwrap();
        assert_eq!(
            unknown_names(&when("terminalFocus && nope && !nope || true")),
            ["nope"]
        );
        let terminal = keybindings::item_for("chat.new").unwrap();
        // Its default holds outside the terminal; the drawer's key holds everywhere.
        let chord = keybindings::item_for("view.terminal").unwrap().default;
        let own = terminal.default_when();
        let bound = keybindings::resolve(&[]);
        assert_eq!(
            clashes(&bound, Some(terminal), chord, own.as_ref()),
            ["Terminal: Toggle"]
        );
        assert!(clashes(&bound, Some(terminal), chord, Some(&when("false"))).is_empty());
        assert_eq!(
            clash_text(&["a", "b", "c", "d"]),
            "Conflicts with a, b, c, and more. The most recent matching binding wins when both \
             conditions can apply."
        );
    }
}
