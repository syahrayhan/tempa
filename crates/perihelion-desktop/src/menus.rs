//! The rows of a menu as T3 Code draws them: 28 px, icons of 16 px in the muted colour, a
//! detail such as a shortcut at the right and destructive rows in the danger colour. A menu is
//! a list of [`Entry`], so what it offers can be read without opening it. The popup, the
//! selection, the focus and the submenus stay the kit's.

use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Styled as _, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, h_flex,
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::motion::FadeIn as _;

pub(crate) type Run = Rc<dyn Fn(&mut Window, &mut App)>;

/// One row, or a submenu when it has `children`.
#[derive(Clone, Default)]
pub(crate) struct Entry {
    pub label: SharedString,
    pub icon: Option<IconName>,
    pub detail: Option<SharedString>,
    pub disabled: bool,
    pub checked: bool,
    pub danger: bool,
    /// A line above the row.
    pub separated: bool,
    pub run: Option<Run>,
    pub children: Vec<Entry>,
}

impl Entry {
    pub(crate) fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            ..Self::default()
        }
    }

    /// A row that puts `text` on the clipboard.
    pub(crate) fn copy(label: impl Into<SharedString>, text: String) -> Self {
        Self::new(label)
            .run(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())))
    }

    pub(crate) fn run(mut self, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.run = Some(Rc::new(run));
        self
    }

    pub(crate) fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub(crate) fn detail(mut self, detail: Option<impl Into<SharedString>>) -> Self {
        self.detail = detail.map(Into::into);
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(crate) fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub(crate) fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub(crate) fn separated(mut self) -> Self {
        self.separated = true;
        self
    }

    pub(crate) fn children(mut self, children: Vec<Entry>) -> Self {
        self.children = children;
        self
    }

    /// A submenu of `children`, or its only row without the extra step. `None` without rows.
    pub(crate) fn submenu_or_single(label: &'static str, mut children: Vec<Entry>) -> Option<Self> {
        match children.len() {
            0 => None,
            1 => children.pop(),
            _ => Some(Entry::new(label).children(children)),
        }
    }
}

/// `child` with a right-click menu of one row that copies `text`, plain without it.
pub(crate) fn copies_on_right_click(
    id: impl Into<ElementId>,
    label: &'static str,
    text: Option<String>,
    child: impl IntoElement,
) -> AnyElement {
    let holder = div().id(id).flex_none().child(child);
    let Some(text) = text else {
        return holder.into_any_element();
    };
    holder
        .context_menu(move |menu, window, cx| {
            let entry = Entry::copy(label, text.clone()).icon(IconName::Copy);
            fill(menu, &[entry], window, cx)
        })
        .into_any_element()
}

/// T3 Code's menu of an archived chat's row.
pub(crate) fn archived(
    unarchive: impl Fn(&mut Window, &mut App) + 'static,
    delete: impl Fn(&mut Window, &mut App) + 'static,
) -> Vec<Entry> {
    vec![
        Entry::new("Unarchive").run(unarchive),
        Entry::new("Delete").danger().run(delete),
    ]
}

/// Puts a line above each group after the first one that has rows.
pub(crate) fn groups(groups: Vec<Vec<Entry>>) -> Vec<Entry> {
    let mut all: Vec<Entry> = Vec::new();
    for mut group in groups {
        if let (false, Some(first)) = (all.is_empty(), group.first_mut()) {
            first.separated = true;
        }
        all.append(&mut group);
    }
    all
}

/// Adds `entries` to `menu`.
// shortcut: the kit draws a submenu's row 26 px high and its line from edge to edge, where
// T3 Code has 28 px and 8 px at the sides; change it when the kit lets a menu say so.
pub(crate) fn fill(
    menu: PopupMenu,
    entries: &[Entry],
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    // With an icon on any row, the others keep the same room for one.
    let column = entries.iter().any(|entry| entry.icon.is_some());
    entries.iter().fold(menu, |menu, entry| {
        let menu = if entry.separated {
            menu.separator()
        } else {
            menu
        };
        let muted = if entry.danger {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        };
        let icon = column.then(|| icon_of(entry.icon, muted));
        if entry.children.is_empty() || entry.disabled {
            let item = item(entry);
            return menu.item(item.when_some(icon, |item, icon| item.icon(icon)));
        }
        let children = entry.children.clone();
        let submenu = PopupMenu::build(window, cx, move |menu, window, cx| {
            fill(menu, &children, window, cx)
        });
        menu.item(
            PopupMenuItem::submenu(entry.label.clone(), submenu)
                .when_some(icon, |item, icon| item.icon(icon)),
        )
    })
}

fn icon_of(icon: Option<IconName>, color: Hsla) -> Icon {
    match icon {
        Some(icon) => Icon::new(icon).text_color(color.opacity(0.8)),
        None => Icon::empty(),
    }
    .size_4()
    // The kit's gap after an icon is 4 px, T3 Code's is 8. On the icon, so that a
    // submenu's row, which the kit draws, lines up with the others.
    .mr_1()
}

/// The row of `entry` without its submenu, in a menu that has no icons.
pub(crate) fn row(entry: &Entry) -> PopupMenuItem {
    item(entry)
}

fn item(entry: &Entry) -> PopupMenuItem {
    let (label, detail) = (entry.label.clone(), entry.detail.clone());
    let danger = entry.danger && !entry.disabled;
    // The comma gives a screen reader a pause between the two.
    let name: SharedString = match &detail {
        Some(detail) => format!("{label}, {detail}").into(),
        None => label.clone(),
    };
    let run = entry.run.clone();
    PopupMenuItem::element(move |_, cx| {
        h_flex()
            .flex_1()
            .min_w_0()
            .h(px(28.))
            .gap_4()
            .items_center()
            .when(danger, |row| row.text_color(cx.theme().danger))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(label.clone())
                    // Scoped by Kit's item id. Hovering or navigating within the
                    // menu does not restart it. Hit targets and focus never move.
                    .reveal("command-label-entrance"),
            )
            .when_some(detail.clone(), |row, detail| {
                row.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(detail),
                )
            })
    })
    .accessibility_label(name)
    .disabled(entry.disabled)
    .checked(entry.checked)
    .on_click(move |_, window, cx| {
        if let Some(run) = &run {
            run(window, cx);
        }
    })
}

/// A plain row.
#[cfg(test)]
pub(crate) fn command(label: impl Into<SharedString>) -> PopupMenuItem {
    row(&Entry::new(label))
}

/// The rows as text, for tests: `---` for a line, `More > Fork thread` for a submenu's row,
/// `(off)` when disabled and `✓` when ticked.
#[cfg(test)]
pub(crate) fn outline(entries: &[Entry]) -> Vec<String> {
    let mut rows = Vec::new();
    for entry in entries {
        if entry.separated {
            rows.push("---".to_owned());
        }
        let off = if entry.disabled { " (off)" } else { "" };
        let tick = if entry.checked { " ✓" } else { "" };
        rows.push(format!("{}{off}{tick}", entry.label));
        for row in outline(&entry.children) {
            rows.push(format!("{} > {row}", entry.label));
        }
    }
    rows
}
