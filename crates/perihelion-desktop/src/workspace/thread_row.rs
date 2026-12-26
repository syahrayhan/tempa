//! What a chat's row in the sidebar looks like, from the layout chosen in
//! Settings. The sidebar fills it from its chats, Settings from samples.

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{Div, Stateful};
use perihelion_engine::{ProjectIcon, RowForm, RowItem, RowLayout, RowLine, RowToken};

use super::*;

/// The gap between two items of a line.
const GAP: Pixels = px(6.);

/// How a chat is drawn in the list.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowKind {
    /// The lines of the layout.
    Card,
    /// One line, for sections that are out of the way.
    Slim,
    /// The title, and what the layout adds, below its project's folder.
    Folder,
    /// A new chat that was not sent: its project over the start of its draft.
    Draft,
}

/// What a chat is up to, in place of its age.
#[derive(Clone)]
pub(crate) struct RowStatus {
    pub(crate) label: SharedString,
    pub(crate) icon: IconName,
    pub(crate) color: gpui_kit::Hsla,
}

type OpenTerminal = Rc<dyn Fn(&mut Window, &mut App)>;

/// What a row can show of a chat.
#[derive(Clone, Default)]
pub(crate) struct ChatRow {
    pub(crate) title: SharedString,
    pub(crate) project: SharedString,
    pub(crate) icon: Option<ProjectIcon>,
    pub(crate) branch: Option<SharedString>,
    /// It works in a worktree of its own.
    pub(crate) worktree: bool,
    pub(crate) terminals: usize,
    pub(crate) subagents: usize,
    pub(crate) provider: Option<SharedString>,
    /// The colour of the account it runs on.
    pub(crate) accent: Option<gpui_kit::Hsla>,
    pub(crate) pinned: bool,
    /// Below a folder: the layout's other items take a second line.
    pub(crate) two_lines: bool,
    pub(crate) draft: bool,
    pub(crate) status: Option<RowStatus>,
    /// How long ago it changed, or when it wakes.
    pub(crate) time: SharedString,
    pub(crate) selected: bool,
    pub(crate) hovered: bool,
    /// Nothing in it asks for the user, so it steps back behind the others.
    pub(crate) recedes: bool,
    /// Shows its running terminal.
    pub(crate) open_terminal: Option<OpenTerminal>,
}

impl ChatRow {
    /// `corner` takes the place of the time and status: the key that opens the
    /// chat, or its actions under the pointer.
    pub(crate) fn render(
        &self,
        id: &SharedString,
        kind: RowKind,
        layout: &RowLayout,
        corner: Option<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        match kind {
            RowKind::Card => self.card(id, layout, corner, cx),
            RowKind::Slim => self.slim(id, layout, corner, cx),
            RowKind::Folder => self.in_folder(id, layout, corner, cx),
            RowKind::Draft => self.unsent(id, layout, corner, cx),
        }
    }

    fn has(&self, token: RowToken) -> bool {
        match token.item {
            RowItem::Branch => self.branch.is_some(),
            RowItem::Terminals => self.terminals > 0,
            RowItem::Subagents => self.subagents > 0,
            RowItem::Provider => self.provider.is_some(),
            _ => true,
        }
    }

    fn card(
        &self,
        id: &SharedString,
        layout: &RowLayout,
        corner: Option<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let [top, middle, bottom] = layout.shown(|token| self.has(token));
        let title_line = layout.title_line();
        let wraps = layout.title_wraps();
        // Two lines are only kept free when every row has the same height, and
        // on the top line, where the corner changes the room for the title.
        let grows = wraps && title_line != RowLine::Top && !layout.same_height;
        let line = |line: RowLine, height: Pixels| {
            let row = h_flex().w_full().min_w_0().gap(GAP).overflow_x_hidden();
            match (wraps && title_line == line, grows) {
                (false, _) => row.h(height).items_center(),
                (true, true) => row.min_h(px(20.)).items_start(),
                (true, false) => row.h(px(40.)).items_start(),
            }
        };
        let items = |tokens: &[RowToken]| -> Vec<AnyElement> {
            tokens
                .iter()
                .filter(|token| self.has(**token))
                .map(|token| self.item(id, *token, layout, cx))
                .collect()
        };

        let mut top = top.unwrap_or_default();
        // A time that ends the top line shares its corner with the actions.
        let time_in_corner = top.last().is_some_and(|token| token.item == RowItem::Time);
        if time_in_corner {
            top.pop();
        }
        let corner = corner.or_else(|| match &self.status {
            // With the time hidden the status stays here, so it never goes missing.
            Some(status) if time_in_corner || layout.is_hidden(RowItem::Time) => {
                Some(status_label(status))
            }
            _ => time_in_corner.then(|| self.age(cx)),
        });
        let leading = usize::from(
            top.first()
                .is_some_and(|token| token.item == RowItem::ProjectIcon),
        );
        let (before_pin, after_pin) = top.split_at(leading);
        v_flex()
            .w_full()
            .min_w_0()
            .child(
                line(RowLine::Top, px(20.))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(GAP)
                            .overflow_x_hidden()
                            .children(self.draft_mark(id, cx))
                            .children(items(before_pin))
                            .children(self.pin_mark(cx))
                            .children(items(after_pin)),
                    )
                    .children(corner),
            )
            .children(middle.map(|tokens| {
                line(RowLine::Middle, px(20.))
                    .mt_1()
                    .children(items(&tokens))
            }))
            .children(bottom.map(|tokens| {
                let height = if title_line == RowLine::Bottom {
                    20.
                } else {
                    16.
                };
                line(RowLine::Bottom, px(height))
                    .mt_0p5()
                    .children(items(&tokens))
            }))
            .into_any_element()
    }

    fn unsent(
        &self,
        id: &SharedString,
        layout: &RowLayout,
        corner: Option<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        // As tall as a chat with something on every line.
        let [_, middle, bottom] = layout.shown(|_| true);
        let height = 20. + middle.map_or(0., |_| 24.) + bottom.map_or(0., |_| 18.);
        v_flex()
            .w_full()
            .min_w_0()
            .min_h(px(height))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .h(px(20.))
                    .gap(GAP)
                    .items_center()
                    .children(self.draft_mark(id, cx))
                    .child(self.project_icon(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_medium()
                            .text_color(theme::palette(cx).sidebar_secondary)
                            .child(self.project.clone()),
                    )
                    .children(corner),
            )
            .child(self.title(false, false, cx).w_full().mt_0p5())
            .into_any_element()
    }

    fn slim(
        &self,
        id: &SharedString,
        layout: &RowLayout,
        corner: Option<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let shows = |item: RowItem| {
            let token = RowToken { item, form: None };
            !layout.is_hidden(item) && self.has(token)
        };
        h_flex()
            .w_full()
            .min_w_0()
            .h(px(20.))
            .gap_2p5()
            .items_center()
            .when(shows(RowItem::ProjectIcon), |this| {
                this.child(self.project_icon(cx).when(!self.hovered, |icon| {
                    icon.opacity(if self.selected { 1. } else { 0.4 })
                }))
            })
            .children(self.draft_mark(id, cx))
            .child(self.title(false, true, cx).text_color(if self.is_lit() {
                cx.theme().sidebar_foreground
            } else {
                theme::palette(cx).sidebar_secondary
            }))
            .children(self.pin_mark(cx))
            .when(shows(RowItem::Terminals), |this| {
                this.child(self.terminals_mark(id, cx))
            })
            .child(corner.unwrap_or_else(|| self.time_or_status(cx)))
            .into_any_element()
    }

    fn in_folder(
        &self,
        id: &SharedString,
        layout: &RowLayout,
        corner: Option<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let (beside, under) = if self.two_lines {
            layout.shown_in_folder(|token| self.has(token))
        } else {
            // One line has room for the running terminal alone.
            let terminals = RowToken {
                item: RowItem::Terminals,
                form: None,
            };
            let shown = !layout.is_hidden(RowItem::Terminals) && self.has(terminals);
            (shown.then_some(terminals).into_iter().collect(), None)
        };
        let items = |tokens: &[RowToken]| -> Vec<AnyElement> {
            tokens
                .iter()
                .filter(|token| self.has(**token))
                .map(|token| self.item(id, *token, layout, cx))
                .collect()
        };
        v_flex()
            .w_full()
            .min_w_0()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .h(px(20.))
                    .gap_2p5()
                    .items_center()
                    .children(self.draft_mark(id, cx))
                    .child(self.title(false, true, cx))
                    .children(items(&beside))
                    .children(self.pin_mark(cx))
                    .child(corner.unwrap_or_else(|| self.time_or_status(cx))),
            )
            .children(under.map(|tokens| {
                h_flex()
                    .w_full()
                    .min_w_0()
                    .mt_0p5()
                    .h(px(16.))
                    .gap(GAP)
                    .items_center()
                    .overflow_x_hidden()
                    .children(items(&tokens))
            }))
            .into_any_element()
    }

    fn item(&self, id: &SharedString, token: RowToken, layout: &RowLayout, cx: &App) -> AnyElement {
        let quiet = theme::palette(cx).sidebar_secondary;
        let text = |value: SharedString| {
            div()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(quiet)
                .child(value)
        };
        match token.item {
            RowItem::Title => {
                // A spacer beside the title takes the free space instead.
                let stretches = !layout
                    .line(layout.title_line())
                    .iter()
                    .any(|token| token.item == RowItem::Spacer);
                self.title(token.form == Some(RowForm::Wrap), stretches, cx)
                    .into_any_element()
            }
            RowItem::ProjectIcon => self.project_icon(cx).into_any_element(),
            RowItem::ProjectName => text(self.project.clone()).into_any_element(),
            RowItem::Branch => {
                let name = self.branch.clone().unwrap_or_default();
                let icon = mark(
                    if self.worktree {
                        IconName::FolderGit2
                    } else {
                        IconName::GitBranch
                    },
                    cx,
                );
                if token.form == Some(RowForm::Compact) {
                    hint(id, "branch", name, h_flex().flex_none().child(icon)).into_any_element()
                } else {
                    h_flex()
                        .min_w_0()
                        .gap(GAP)
                        .items_center()
                        .child(icon)
                        .child(text(name))
                        .into_any_element()
                }
            }
            RowItem::Terminals => self.terminals_mark(id, cx),
            RowItem::Subagents => {
                let label = match self.subagents {
                    1 => "1 subagent running".into(),
                    count => format!("{count} subagents running"),
                };
                let count = h_flex()
                    .flex_none()
                    .gap_1()
                    .items_center()
                    .text_xs()
                    .text_color(quiet)
                    .child(Icon::new(IconName::Bot).size(px(14.)))
                    .child(self.subagents.to_string());
                hint(id, "subagents", label.into(), count).into_any_element()
            }
            RowItem::Provider => {
                let provider = self.provider.clone().unwrap_or_default();
                let mark =
                    identity::provider_mark(&provider, 14., theme::palette(cx).sidebar_muted);
                let dimmed = div().opacity(0.6).child(mark).into_any_element();
                identity::with_accent(dimmed, self.accent, cx.theme().sidebar)
            }
            RowItem::Time => self.time_or_status(cx),
            // An empty item still adds a gap, which would cut the text before it.
            RowItem::Spacer => div().flex_1().ml(-GAP).into_any_element(),
        }
    }

    fn title(&self, wraps: bool, stretches: bool, cx: &App) -> Div {
        div()
            .min_w(px(48.))
            .when(stretches, |this| this.flex_1())
            .map(|this| {
                if wraps {
                    this.whitespace_normal().line_clamp(2)
                } else {
                    this.truncate()
                }
            })
            .text_sm()
            .when(!self.recedes, |this| this.font_medium())
            .text_color(if self.recedes && !self.is_lit() {
                cx.theme().sidebar_foreground.opacity(0.75)
            } else {
                cx.theme().sidebar_foreground
            })
            .child(self.title.clone())
    }

    fn is_lit(&self) -> bool {
        self.selected || self.hovered
    }

    fn project_icon(&self, cx: &App) -> Div {
        identity::project_tile(&self.project, self.icon.as_ref(), 16., cx)
    }

    fn terminals_mark(&self, id: &SharedString, cx: &App) -> AnyElement {
        let label = match self.terminals {
            1 => "1 terminal process running".into(),
            count => format!("{count} terminal processes running"),
        };
        let icon = Icon::new(IconName::Terminal)
            .size(px(12.))
            .text_color(theme::palette(cx).added);
        hint(
            id,
            "terminals",
            label.into(),
            h_flex().flex_none().child(icon),
        )
        .when_some(self.open_terminal.clone(), |this, open| {
            this.cursor_pointer().on_click(move |_, window, cx| {
                cx.stop_propagation();
                open(window, cx);
            })
        })
        .into_any_element()
    }

    fn draft_mark(&self, id: &SharedString, cx: &App) -> Option<AnyElement> {
        let icon = Icon::new(IconName::SquarePen)
            .size(px(12.))
            .text_color(theme::palette(cx).warning);
        self.draft.then(|| {
            hint(
                id,
                "draft",
                "Unsent draft".into(),
                h_flex().flex_none().child(icon),
            )
            .into_any_element()
        })
    }

    fn pin_mark(&self, cx: &App) -> Option<Icon> {
        self.pinned.then(|| mark(IconName::Pin, cx))
    }

    fn time_or_status(&self, cx: &App) -> AnyElement {
        match &self.status {
            Some(status) => status_label(status),
            None => self.age(cx),
        }
    }

    fn age(&self, cx: &App) -> AnyElement {
        div()
            .flex_none()
            .text_xs()
            .text_color(theme::palette(cx).sidebar_secondary)
            .child(self.time.clone())
            .into_any_element()
    }
}

fn mark(icon: IconName, cx: &App) -> Icon {
    Icon::new(icon)
        .size(px(12.))
        .text_color(theme::palette(cx).sidebar_muted)
}

fn status_label(status: &RowStatus) -> AnyElement {
    h_flex()
        .flex_none()
        .gap_1()
        .items_center()
        .text_xs()
        .font_medium()
        .text_color(status.color)
        .child(Icon::new(status.icon).size(px(14.)))
        .child(status.label.clone())
        .into_any_element()
}

/// An icon that says what it is under the pointer.
fn hint(id: &SharedString, part: &str, label: SharedString, content: Div) -> Stateful<Div> {
    content
        .id(SharedString::from(format!("{part}-{id}")))
        .aria_label(label.clone())
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
}
