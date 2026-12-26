//! The pickers with a search field behind the "Author", "Labels" and "Assignee" rows of
//! "Filters", as in T3 Code. They offer only what the page has read already, and draw only
//! the rows in view.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IndexPath, Sizable as _, ThemeStyled as _, h_flex,
    list::{List, ListDelegate, ListItem, ListState},
    menu::PopupMenuItem,
};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString, Styled as _,
    Subscription, Task, WeakEntity, Window, anchored, deferred, div, prelude::FluentBuilder as _,
    px,
};

use super::ListPage;
use super::filters::said_value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Which {
    Author,
    Labels,
    IssueLabels,
    Assignee,
}

impl Which {
    fn title(self) -> &'static str {
        match self {
            Self::Author => "Author",
            Self::Labels | Self::IssueLabels => "Labels",
            Self::Assignee => "Assignee",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Author | Self::Assignee => IconName::UserRound,
            Self::Labels | Self::IssueLabels => IconName::Tag,
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Self::Author => "Search authors",
            Self::Labels | Self::IssueLabels => "Search labels",
            Self::Assignee => "Search people",
        }
    }

    fn empty(self) -> &'static str {
        match self {
            Self::Author => "No authors found",
            Self::Labels | Self::IssueLabels => "No labels found",
            Self::Assignee => "No people found",
        }
    }

    /// How many can be picked at once: T3 Code's limits. `None` for a picker of one,
    /// which also offers "Anyone".
    fn most(self) -> Option<usize> {
        match self {
            Self::Labels => Some(10),
            Self::IssueLabels => Some(20),
            Self::Author | Self::Assignee => None,
        }
    }

    /// Whether two names are one pick. The pull requests are narrowed here, where case does
    /// not count; the labels of issues go to the host, which may have both "Bug" and "bug".
    fn same(self, a: &str, b: &str) -> bool {
        match self {
            Self::IssueLabels => a == b,
            _ => a.to_lowercase() == b.to_lowercase(),
        }
    }

    /// What the menu row says is picked.
    pub(super) fn said(self, picked: &[String]) -> SharedString {
        match (self, picked) {
            (Self::Author | Self::Assignee, []) => "Anyone".into(),
            (Self::Author | Self::Assignee, [one, ..]) => one.clone().into(),
            (_, []) => "Any".into(),
            (Self::IssueLabels, [one]) => one.clone().into(),
            (Self::IssueLabels, all) => format!("{} labels", all.len()).into(),
            (_, all) => format!("{} selected", all.len()).into(),
        }
    }
}

/// A name that can be picked, and what is said beside it.
#[derive(Clone)]
pub(super) struct Offered {
    pub(super) name: String,
    pub(super) note: Option<SharedString>,
}

impl From<String> for Offered {
    fn from(name: String) -> Self {
        Self { name, note: None }
    }
}

pub(super) struct Offers {
    which: Which,
    page: WeakEntity<ListPage>,
    all: Vec<Offered>,
    /// The places in `all` that the search keeps.
    shown: Vec<usize>,
    pub(super) picked: Vec<String>,
    selected: Option<IndexPath>,
    searching: bool,
}

impl Offers {
    /// "Anyone" leads a picker of one, but not a search: there Enter takes the
    /// first match.
    fn lead(&self) -> usize {
        usize::from(self.which.most().is_none() && !self.searching)
    }

    /// The name on row `row`; `None` for "Anyone".
    pub(super) fn name_at(&self, row: usize) -> Option<&Offered> {
        let at = *self.shown.get(row.checked_sub(self.lead())?)?;
        self.all.get(at)
    }

    fn is_picked(&self, name: &str) -> bool {
        self.picked.iter().any(|one| self.which.same(one, name))
    }

    pub(super) fn search(&mut self, query: &str) {
        let query = query.trim().to_lowercase();
        self.searching = !query.is_empty();
        self.shown = (0..self.all.len())
            .filter(|&at| self.all[at].name.to_lowercase().contains(&query))
            .collect();
    }
}

impl ListDelegate for Offers {
    type Item = ListItem;

    fn perform_search(
        &mut self,
        query: &str,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        self.search(query);
        cx.notify();
        Task::ready(())
    }

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.lead() + self.shown.len()
    }

    fn item_accessibility_label(&self, ix: IndexPath, _: &App) -> Option<SharedString> {
        let (name, on) = match self.name_at(ix.row) {
            Some(offered) => (offered.name.as_str(), self.is_picked(&offered.name)),
            None => ("Anyone", self.picked.is_empty()),
        };
        Some(match on {
            true => format!("{name}, picked").into(),
            false => name.to_owned().into(),
        })
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let offered = self.name_at(ix.row);
        let on = match offered {
            Some(offered) => self.is_picked(&offered.name),
            None => self.picked.is_empty(),
        };
        let name: SharedString = match offered {
            Some(offered) => offered.name.clone().into(),
            None => "Anyone".into(),
        };
        let note = offered.and_then(|offered| offered.note.clone());
        Some(
            ListItem::new(("page-pick", ix.row))
                .check_icon(IconName::Check)
                .confirmed(on)
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .text_sm()
                        .child(div().flex_1().min_w_0().truncate().child(name))
                        .children(note.map(|note| {
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(note)
                        })),
                ),
        )
    }

    fn render_section_footer(
        &mut self,
        _: usize,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<impl IntoElement> {
        (self.shown.is_empty() && self.lead() > 0).then(|| self.note(cx))
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        self.note(cx)
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) {
        self.selected = ix;
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        let Some(ix) = self.selected else {
            return;
        };
        let name = self.name_at(ix.row).map(|offered| offered.name.clone());
        let which = self.which;
        match which.most() {
            None => self.picked = name.iter().cloned().collect(),
            Some(most) => {
                let Some(name) = name.clone() else {
                    return;
                };
                if self.is_picked(&name) {
                    self.picked.retain(|one| !which.same(one, &name));
                } else if self.picked.len() < most {
                    self.picked.push(name);
                } else {
                    return;
                }
            }
        }
        let picked = self.picked.clone();
        let _ = self.page.update(cx, |page, cx| {
            page.take_picked(which, picked, cx);
            if which.most().is_none() {
                page.close_picker(window, cx);
            }
        });
        cx.notify();
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        // Escape closes the picker and goes no further.
        cx.stop_propagation();
        let _ = self
            .page
            .update(cx, |page, cx| page.close_picker(window, cx));
    }
}

impl Offers {
    fn note(&self, cx: &App) -> AnyElement {
        div()
            .py_3()
            .w_full()
            .text_center()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(self.which.empty())
            .into_any_element()
    }
}

/// The open picker.
pub(super) struct FilterPicker {
    pub(super) which: Which,
    pub(super) list: Entity<ListState<Offers>>,
    /// Where the keys went before it opened.
    back: Option<FocusHandle>,
    focus: FocusHandle,
    /// Tab leaves the picker, which closes it.
    _left: Subscription,
}

impl ListPage {
    pub(super) fn open_picker(
        &mut self,
        which: Which,
        offered: Vec<Offered>,
        picked: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let offers = Offers {
            which,
            page: cx.entity().downgrade(),
            shown: (0..offered.len()).collect(),
            all: offered,
            picked,
            selected: None,
            searching: false,
        };
        let list = cx.new(|cx| ListState::new(offers, window, cx).searchable(true));
        let back = window.focused(cx);
        let focus = cx.focus_handle();
        let left = cx.on_focus_out(&focus, window, |this, _, window, cx| {
            // A window that goes behind another keeps its focus.
            let left = this.picker.as_ref();
            if left.is_some_and(|picker| !picker.focus.contains_focused(window, cx)) {
                this.picker = None;
                cx.notify();
            }
        });
        self.picker = Some(FilterPicker {
            which,
            list: list.clone(),
            back,
            focus,
            _left: left,
        });
        // After the menu that asked has closed and given the keys back.
        cx.defer_in(window, move |_, window, cx| {
            list.update(cx, |list, cx| list.focus(window, cx));
        });
        cx.notify();
    }

    fn take_picked(&mut self, which: Which, picked: Vec<String>, cx: &mut Context<Self>) {
        match which {
            Which::Author => {
                self.narrow_prs(cx, |filter| filter.author = picked.into_iter().next())
            }
            Which::Labels => self.narrow_prs(cx, |filter| filter.labels = picked),
            Which::IssueLabels => self.narrow_issues(cx, |filter| filter.labels = picked),
            Which::Assignee => {
                self.narrow_issues(cx, |filter| filter.assignee = picked.into_iter().next())
            }
        }
    }

    pub(super) fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(back) = self.picker.take().and_then(|picker| picker.back) {
            back.focus(window, cx);
        }
        cx.notify();
    }

    /// The "Filters" button, with the open picker under it.
    pub(super) fn with_picker(&self, filters: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let panel = self.picker.as_ref().map(|picker| {
            let list = List::new(&picker.list)
                .search_placeholder(picker.which.placeholder())
                .small()
                .max_h(px(320.));
            div()
                .id("page-picker")
                .track_focus(&picker.focus)
                .occlude()
                .popover_style(cx)
                .w(px(288.))
                .mt_1()
                .p_1()
                .child(list)
                // What is clicked takes the keys after this, if it wants them.
                .on_mouse_down_out(cx.listener(|this, _, window, cx| this.close_picker(window, cx)))
        });
        div()
            .relative()
            .child(filters)
            .when_some(panel, |this, panel| {
                this.child(
                    div().absolute().right_0().bottom_0().child(
                        deferred(
                            anchored()
                                .anchor(Anchor::TopRight)
                                .snap_to_window_with_margin(px(8.))
                                .child(panel),
                        )
                        .with_priority(1),
                    ),
                )
            })
            .into_any_element()
    }
}

/// A row of "Filters" that opens a picker: its name, and at the right end what is picked.
pub(super) fn picker_row(
    owner: &WeakEntity<ListPage>,
    which: Which,
    picked: Vec<String>,
    offered: impl Fn() -> Vec<Offered> + 'static,
) -> PopupMenuItem {
    let owner = owner.clone();
    let value = which.said(&picked);
    let spoken = said_value(which.title(), &value);
    PopupMenuItem::element(move |_, cx| {
        let muted = cx.theme().muted_foreground;
        h_flex()
            .w_full()
            .min_w_0()
            .gap_3()
            .child(div().flex_1().child(which.title()))
            .child(
                div()
                    .max_w(px(128.))
                    .truncate()
                    .text_xs()
                    .text_color(muted)
                    .child(value.clone()),
            )
            .child(Icon::new(IconName::ChevronRight).size_3().text_color(muted))
    })
    .icon(which.icon())
    .accessibility_label(spoken)
    .on_click(move |_, window, cx| {
        let (offered, picked) = (offered(), picked.clone());
        let _ = owner.update(cx, |this, cx| {
            this.open_picker(which, offered, picked, window, cx);
        });
    })
}
