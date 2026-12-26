//! Which items a chat's row in the sidebar shows, and on which line.
//! Ported from T3 Code's `sidebarRowLayout` and `threadRowLayout`, without the
//! items Perihelion has no data for (environment, pull request, issues).

use std::collections::{BTreeMap, HashSet};

/// The saved layout: item ids, or `id:form`, by line. Empty means the default,
/// so later changes of the default still reach it.
pub type StoredRowLayout = BTreeMap<String, Vec<String>>;

/// The key beside the lines that holds the lines kept when empty.
const KEEP: &str = "keep";

/// Something a row can show. The ids are saved, so never rename one.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RowItem {
    Title,
    ProjectIcon,
    ProjectName,
    Branch,
    Terminals,
    Subagents,
    Provider,
    Time,
    /// Takes the free space of its line. The only item that may repeat.
    Spacer,
}

impl RowItem {
    pub const ALL: [Self; 9] = [
        Self::Title,
        Self::ProjectIcon,
        Self::ProjectName,
        Self::Branch,
        Self::Terminals,
        Self::Subagents,
        Self::Provider,
        Self::Time,
        Self::Spacer,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::ProjectIcon => "projectIcon",
            Self::ProjectName => "projectName",
            Self::Branch => "branch",
            Self::Terminals => "terminals",
            Self::Subagents => "subagents",
            Self::Provider => "agents",
            Self::Time => "time",
            Self::Spacer => "spacer",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Title => "Thread title",
            Self::ProjectIcon => "Project icon",
            Self::ProjectName => "Project name",
            Self::Branch => "Branch and worktree",
            Self::Terminals => "Running terminals",
            Self::Subagents => "Running subagents",
            Self::Provider => "Provider",
            Self::Time => "Time and status",
            Self::Spacer => "Spacer",
        }
    }

    /// The looks it can take, the default first; empty for items with one look.
    pub fn forms(self) -> &'static [RowForm] {
        match self {
            Self::Title => &[RowForm::Truncate, RowForm::Wrap],
            Self::Branch => &[RowForm::Wide, RowForm::Compact],
            _ => &[],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowForm {
    Truncate,
    Wrap,
    Wide,
    Compact,
}

impl RowForm {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Truncate => "truncate",
            Self::Wrap => "wrap",
            Self::Wide => "wide",
            Self::Compact => "compact",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Truncate => "One line",
            Self::Wrap => "Wrap to two lines",
            Self::Wide => "Icon and name",
            Self::Compact => "Icon only",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RowLine {
    Top,
    Middle,
    Bottom,
    Hidden,
}

impl RowLine {
    pub const ALL: [Self; 4] = [Self::Top, Self::Middle, Self::Bottom, Self::Hidden];
    /// The lines a row draws.
    pub const SHOWN: [Self; 3] = [Self::Top, Self::Middle, Self::Bottom];

    pub fn id(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Middle => "middle",
            Self::Bottom => "bottom",
            Self::Hidden => "hidden",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Top => "Top",
            Self::Middle => "Middle",
            Self::Bottom => "Bottom",
            Self::Hidden => "Hidden",
        }
    }

    fn default_items(self) -> &'static [&'static str] {
        match self {
            Self::Top => &["projectIcon", "projectName", "spacer", "time"],
            Self::Middle => &["title"],
            Self::Bottom => &["spacer", "terminals", "subagents", "agents"],
            Self::Hidden => &["branch"],
        }
    }
}

/// An item in its place, with the look it takes if it has more than one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RowToken {
    pub item: RowItem,
    pub form: Option<RowForm>,
}

impl RowToken {
    fn new(item: RowItem) -> Self {
        Self {
            item,
            form: item.forms().first().copied(),
        }
    }

    fn parse(stored: &str) -> Option<Self> {
        let (id, form) = stored.split_once(':').unwrap_or((stored, ""));
        let item = RowItem::ALL.into_iter().find(|item| item.id() == id)?;
        let form = item
            .forms()
            .iter()
            .copied()
            .find(|known| known.id() == form);
        Some(Self {
            form: form.or(Self::new(item).form),
            ..Self::new(item)
        })
    }

    /// As it is saved: `id`, or `id:form`.
    pub fn stored(self) -> String {
        match self.form {
            Some(form) => format!("{}:{}", self.item.id(), form.id()),
            None => self.item.id().to_owned(),
        }
    }
}

/// Why `stored` is not a layout as it stands. A saved layout is read
/// leniently; one that is asked for is not.
pub fn row_layout_problem(stored: &StoredRowLayout) -> Option<String> {
    let mut placed = HashSet::new();
    for (line, items) in stored {
        if line == KEEP {
            continue;
        }
        let Some(line) = RowLine::ALL.into_iter().find(|known| known.id() == line) else {
            return Some(format!("there is no line {line}."));
        };
        for stored in items {
            let Some(token) = RowToken::parse(stored)
                .filter(|token| stored == token.item.id() || *stored == token.stored())
            else {
                return Some(format!("there is no item {stored}."));
            };
            if token.item == RowItem::Title && line == RowLine::Hidden {
                return Some("the title can't be hidden.".into());
            }
            if token.item != RowItem::Spacer && !placed.insert(token.item) {
                return Some(format!("{} is there twice.", token.item.id()));
            }
        }
    }
    None
}

/// Where an item sits: its line, and its place on that line.
pub type RowPlace = (RowLine, usize);

/// What the three lines of a row hold; `None` for a line that folds away.
pub type ShownLines = [Option<Vec<RowToken>>; 3];

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RowLayout {
    lines: [Vec<RowToken>; 4],
    /// Empty lines keep their place, so every row has the same height.
    pub same_height: bool,
}

impl Default for RowLayout {
    fn default() -> Self {
        Self::resolve(&StoredRowLayout::new())
    }
}

impl RowLayout {
    /// The layout to draw. Every item has one place: unknown and repeated ones
    /// are ignored, and those the saved layout never mentions, such as items
    /// added later, take their default line.
    pub fn resolve(stored: &StoredRowLayout) -> Self {
        let saved = |line: RowLine| stored.get(line.id()).map(Vec::as_slice).unwrap_or_default();
        let has_stored = RowLine::ALL.iter().any(|line| !saved(*line).is_empty());
        let mut layout = Self {
            lines: Default::default(),
            same_height: has_stored
                && stored.get(KEEP).is_some_and(|kept| {
                    kept.iter().any(|line| line == "middle" || line == "bottom")
                }),
        };
        let mut placed = HashSet::new();
        let mut place = |line: RowLine, token: RowToken| {
            let line = match token.item {
                RowItem::Spacer if line == RowLine::Hidden => return,
                RowItem::Spacer => line,
                item if !placed.insert(item) => return,
                // Every row needs its title.
                RowItem::Title if line == RowLine::Hidden => RowLine::Middle,
                _ => line,
            };
            layout.lines[line as usize].push(token);
        };
        for line in RowLine::ALL {
            for token in saved(line).iter().filter_map(|item| RowToken::parse(item)) {
                place(line, token);
            }
        }
        for line in RowLine::ALL {
            for token in line
                .default_items()
                .iter()
                .filter_map(|item| RowToken::parse(item))
            {
                if !has_stored || token.item != RowItem::Spacer {
                    place(line, token);
                }
            }
        }
        layout
    }

    /// How it is saved: nothing at all when it is the default.
    pub fn stored(&self) -> StoredRowLayout {
        if self.is_default() {
            return StoredRowLayout::new();
        }
        let mut stored: StoredRowLayout = RowLine::ALL
            .into_iter()
            .map(|line| {
                let items = self.line(line).iter().map(|token| token.stored());
                (line.id().to_owned(), items.collect())
            })
            .collect();
        if self.same_height {
            stored.insert(KEEP.into(), vec!["middle".into(), "bottom".into()]);
        }
        stored
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn line(&self, line: RowLine) -> &[RowToken] {
        &self.lines[line as usize]
    }

    pub fn is_hidden(&self, item: RowItem) -> bool {
        self.line(RowLine::Hidden)
            .iter()
            .any(|token| token.item == item)
    }

    /// The line the title is on.
    pub fn title_line(&self) -> RowLine {
        self.line_of(RowItem::Title)
    }

    fn line_of(&self, item: RowItem) -> RowLine {
        RowLine::ALL
            .into_iter()
            .find(|line| self.line(*line).iter().any(|token| token.item == item))
            .unwrap_or(RowLine::Middle)
    }

    /// Whether a long title may take a second line.
    pub fn title_wraps(&self) -> bool {
        self.line(self.title_line())
            .iter()
            .any(|token| token.form == Some(RowForm::Wrap))
    }

    /// Moves an item to `to`, counted without the item itself; a place past the
    /// end appends. Returns where it is now: `None` for a spacer, which goes
    /// away when it is hidden. The title stays when it would be hidden.
    pub fn move_item(&mut self, from: RowPlace, to: RowPlace) -> Option<RowPlace> {
        let token = *self.line(from.0).get(from.1)?;
        let hides = to.0 == RowLine::Hidden;
        if hides && token.item == RowItem::Title {
            return Some(from);
        }
        self.lines[from.0 as usize].remove(from.1);
        if hides && token.item == RowItem::Spacer {
            return None;
        }
        let line = &mut self.lines[to.0 as usize];
        let at = to.1.min(line.len());
        line.insert(at, token);
        Some((to.0, at))
    }

    pub fn set_form(&mut self, (line, at): RowPlace, form: RowForm) {
        if let Some(token) = self.lines[line as usize].get_mut(at)
            && token.item.forms().contains(&form)
        {
            token.form = Some(form);
        }
    }

    pub fn add_spacer(&mut self) {
        self.lines[RowLine::Bottom as usize].push(RowToken::new(RowItem::Spacer));
    }

    /// What each line of a row holds. A line with nothing but the provider and
    /// spacers folds, and its provider joins the title's line. With the same
    /// height for all rows, a line folds only when the layout leaves it empty.
    pub fn shown(&self, has_content: impl Fn(RowToken) -> bool) -> ShownLines {
        let title_line = self.title_line();
        let folds = |line: RowLine| {
            let tokens = self.line(line);
            line != RowLine::Top
                && line != title_line
                && !(self.same_height && !tokens.is_empty())
                && !tokens.iter().any(|token| {
                    !matches!(token.item, RowItem::Provider | RowItem::Spacer)
                        && has_content(*token)
                })
        };
        RowLine::SHOWN.map(|line| {
            if folds(line) {
                return None;
            }
            let mut tokens = self.line(line).to_vec();
            if line == title_line {
                let joining = RowLine::SHOWN
                    .into_iter()
                    .filter(|line| folds(*line))
                    .flat_map(|line| self.line(line))
                    .filter(|token| token.item == RowItem::Provider);
                tokens.extend(joining);
            }
            Some(tokens)
        })
    }

    /// The two lines of a row below its project's folder, which names the
    /// project already: what stands beside the title, and everything else.
    /// The title and the time have places of their own there.
    pub fn shown_in_folder(
        &self,
        has_content: impl Fn(RowToken) -> bool,
    ) -> (Vec<RowToken>, Option<Vec<RowToken>>) {
        let title_line = self.title_line();
        let own = |line: RowLine| {
            self.line(line).iter().copied().filter(|token| {
                !matches!(
                    token.item,
                    RowItem::ProjectIcon | RowItem::ProjectName | RowItem::Title | RowItem::Time
                )
            })
        };
        let mut beside: Vec<RowToken> = own(title_line).collect();
        let joined: Vec<RowToken> = RowLine::SHOWN
            .into_iter()
            .filter(|line| *line != title_line)
            .flat_map(own)
            .collect();
        let under = without_stray_spacers(&joined);
        let kept = self.same_height && !under.is_empty();
        let filled = under.iter().any(|token| {
            !matches!(token.item, RowItem::Provider | RowItem::Spacer) && has_content(*token)
        });
        if kept || filled {
            return (beside, Some(under));
        }
        beside.extend(
            under
                .into_iter()
                .filter(|token| token.item == RowItem::Provider),
        );
        (beside, None)
    }
}

/// Spacers only make sense between two items.
fn without_stray_spacers(tokens: &[RowToken]) -> Vec<RowToken> {
    let is_spacer = |token: &RowToken| token.item == RowItem::Spacer;
    let mut kept: Vec<RowToken> = Vec::new();
    for (at, token) in tokens.iter().enumerate() {
        let stray = kept.last().is_none_or(is_spacer) || tokens[at..].iter().all(is_spacer);
        if !is_spacer(token) || !stray {
            kept.push(*token);
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(lines: &[(&str, &[&str])]) -> StoredRowLayout {
        lines
            .iter()
            .map(|(line, items)| {
                let items = items.iter().map(|item| (*item).to_owned()).collect();
                ((*line).to_owned(), items)
            })
            .collect()
    }

    fn ids(tokens: &[RowToken]) -> Vec<String> {
        tokens.iter().map(|token| token.stored()).collect()
    }

    fn everything(_: RowToken) -> bool {
        true
    }

    #[test]
    fn an_empty_layout_is_the_default_and_saves_as_nothing() {
        let layout = RowLayout::default();
        assert_eq!(
            ids(layout.line(RowLine::Top)),
            ["projectIcon", "projectName", "spacer", "time"]
        );
        assert_eq!(ids(layout.line(RowLine::Middle)), ["title:truncate"]);
        assert_eq!(ids(layout.line(RowLine::Hidden)), ["branch:wide"]);
        assert!(layout.is_default() && layout.stored().is_empty());
        for item in RowItem::ALL {
            let places = RowLine::ALL
                .iter()
                .flat_map(|line| layout.line(*line))
                .filter(|token| token.item == item)
                .count();
            assert!(places >= 1, "{} has no default place", item.id());
        }
    }

    #[test]
    fn damaged_layouts_place_every_item_once() {
        let layout = RowLayout::resolve(&stored(&[
            (
                "top",
                &[
                    "time",
                    "time",
                    "environment:wide",
                    "nonsense",
                    "branch:huge",
                ],
            ),
            ("middle", &["projectName"]),
            ("hidden", &["title:wrap", "spacer", "projectIcon"]),
            ("sideways", &["terminals"]),
        ]));
        assert_eq!(ids(layout.line(RowLine::Top)), ["time", "branch:wide"]);
        // A hidden title comes back; items nobody mentions take their default.
        assert_eq!(
            ids(layout.line(RowLine::Middle)),
            ["projectName", "title:wrap"]
        );
        assert_eq!(
            ids(layout.line(RowLine::Bottom)),
            ["terminals", "subagents", "agents"]
        );
        assert_eq!(ids(layout.line(RowLine::Hidden)), ["projectIcon"]);
        assert_eq!(RowLayout::resolve(&layout.stored()), layout);
    }

    #[test]
    fn items_move_between_lines_but_the_title_never_hides() {
        let mut layout = RowLayout::default();
        // Counted without the item itself.
        assert_eq!(
            layout.move_item((RowLine::Top, 0), (RowLine::Top, 1)),
            Some((RowLine::Top, 1))
        );
        assert_eq!(
            ids(layout.line(RowLine::Top)),
            ["projectName", "projectIcon", "spacer", "time"]
        );
        assert_eq!(
            layout.move_item((RowLine::Hidden, 0), (RowLine::Bottom, 99)),
            Some((RowLine::Bottom, 4))
        );
        assert_eq!(
            layout.move_item((RowLine::Middle, 0), (RowLine::Hidden, 0)),
            Some((RowLine::Middle, 0))
        );
        assert_eq!(
            layout.move_item((RowLine::Top, 2), (RowLine::Hidden, 0)),
            None
        );
        assert_eq!(
            ids(layout.line(RowLine::Top)),
            ["projectName", "projectIcon", "time"]
        );
        assert_eq!(
            layout.move_item((RowLine::Top, 9), (RowLine::Bottom, 0)),
            None
        );
        layout.set_form((RowLine::Middle, 0), RowForm::Wrap);
        layout.set_form((RowLine::Middle, 0), RowForm::Compact);
        assert!(layout.title_wraps());
        layout.same_height = true;
        assert_eq!(RowLayout::resolve(&layout.stored()), layout);
    }

    #[test]
    fn a_line_without_content_folds_and_its_provider_joins_the_title() {
        let mut layout = RowLayout::default();
        let [top, middle, bottom] =
            layout.shown(|token| !matches!(token.item, RowItem::Terminals | RowItem::Subagents));
        assert_eq!(top.unwrap().len(), 4);
        assert_eq!(ids(&middle.unwrap()), ["title:truncate", "agents"]);
        assert_eq!(bottom, None);

        let [_, middle, bottom] = layout.shown(everything);
        assert_eq!(ids(&middle.unwrap()), ["title:truncate"]);
        assert_eq!(bottom.unwrap().len(), 4);

        layout.same_height = true;
        let [_, middle, bottom] = layout.shown(|_| false);
        assert_eq!(ids(&middle.unwrap()), ["title:truncate"]);
        assert!(bottom.is_some());
        // A line the layout leaves empty adds no blank line to every row.
        for _ in 0..4 {
            layout.move_item((RowLine::Bottom, 0), (RowLine::Top, 0));
        }
        assert_eq!(layout.shown(|_| false)[2], None);
    }

    #[test]
    fn a_folder_row_leaves_out_what_the_folder_says() {
        let mut layout = RowLayout::default();
        let quiet =
            |token: RowToken| !matches!(token.item, RowItem::Terminals | RowItem::Subagents);
        let (beside, under) = layout.shown_in_folder(quiet);
        assert_eq!((ids(&beside), under), (vec!["agents".to_owned()], None));

        layout.move_item((RowLine::Hidden, 0), (RowLine::Bottom, 0));
        let (beside, under) = layout.shown_in_folder(quiet);
        assert!(beside.is_empty());
        assert_eq!(
            ids(&under.unwrap()),
            ["branch:wide", "spacer", "terminals", "subagents", "agents"]
        );
    }
}
