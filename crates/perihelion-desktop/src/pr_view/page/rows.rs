//! The lines of the lists, as T3 Code draws them: a row's state, title and number over who
//! opened it, where, its labels, what it waits on and when it changed.

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _, h_flex, menu::ContextMenuExt as _, spinner::Spinner,
    tooltip::Tooltip, v_flex,
};
use gpui_kit::{
    AnyElement, App, Context, Div, Hsla, InteractiveElement as _, IntoElement, MouseMoveEvent,
    ParentElement as _, Rgba, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    div, prelude::FluentBuilder as _, px,
};
use perihelion_engine::{review_requested, says};
use perihelion_git::{ChecksState, PrHost, PrRow, PrState, ReviewDecision};

use super::issues::IssueSource;
use super::{ListPage, PageKind, key, open_in_browser, quick_actions};
use crate::menus::{self, Entry};
use crate::motion::Button;
use crate::pr_view::age;
use crate::pr_view::header::state_look;
use crate::pr_view::summary::avatar;
use crate::theme;

/// Below this list width a title takes two lines and what the row waits on a line of its own.
pub(super) const NARROW_W: f32 = 448.;
/// The page's text column, with the 24 px at each side.
pub(super) const COLUMN_W: f32 = 1152.;
/// Rows drawn while the first ones are read.
const GHOSTS: usize = 7;

/// What an open pull request waits on, in T3 Code's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Waits {
    ChecksFailing,
    Conflicts,
    ChangesRequested,
    Draft,
    YourReview,
    ChecksRunning,
    ReviewRequired,
    ReadyToMerge,
    Approved,
    ChecksPassing,
}

/// `asked` says the signed-in account is asked to review it.
pub(super) fn waits_on(row: &PrRow, asked: bool) -> Option<Waits> {
    if row.info.state != "OPEN" {
        return None;
    }
    let review = row.review;
    Some(match row.checks {
        Some(ChecksState::Failing) => Waits::ChecksFailing,
        _ if row.conflicting => Waits::Conflicts,
        _ if review == Some(ReviewDecision::ChangesRequested) => Waits::ChangesRequested,
        _ if row.info.is_draft => Waits::Draft,
        _ if asked => Waits::YourReview,
        Some(ChecksState::Pending) => Waits::ChecksRunning,
        _ if review == Some(ReviewDecision::ReviewRequired) => Waits::ReviewRequired,
        checks if review == Some(ReviewDecision::Approved) => match checks {
            Some(_) => Waits::ReadyToMerge,
            None => Waits::Approved,
        },
        Some(ChecksState::Passing) => Waits::ChecksPassing,
        None => return None,
    })
}

impl Waits {
    fn look(self, base: &str, cx: &App) -> (IconName, Hsla, SharedString) {
        let palette = theme::palette(cx);
        let muted = cx.theme().muted_foreground;
        let (icon, tone, word) = match self {
            Self::ChecksFailing => (IconName::CircleX, cx.theme().danger, "Checks failing"),
            Self::Conflicts => {
                return (
                    IconName::TriangleAlert,
                    palette.warning,
                    format!("Conflicts with {base}").into(),
                );
            }
            Self::ChangesRequested => (IconName::UserRoundX, palette.warning, "Changes requested"),
            Self::Draft => (IconName::GitPullRequestDraft, muted, "Draft"),
            Self::YourReview => (IconName::Eye, muted, "Your review"),
            Self::ChecksRunning => (IconName::LoaderCircle, palette.warning, "Checks running"),
            Self::ReviewRequired => (IconName::UserRound, muted.opacity(0.6), "Review required"),
            Self::ReadyToMerge => (IconName::CircleCheck, palette.added, "Ready to merge"),
            Self::Approved => (IconName::UserCheck, palette.added, "Approved"),
            Self::ChecksPassing => (IconName::CircleCheck, palette.added, "Checks passing"),
        };
        (icon, tone, word.into())
    }
}

/// `share` of `color` with the rest of `with`.
fn mixed(color: Hsla, with: Hsla, share: f32) -> Hsla {
    let (a, b) = (Rgba::from(color), Rgba::from(with));
    let part = |a: f32, b: f32| a * share + b * (1. - share);
    Rgba {
        r: part(a.r, b.r),
        g: part(a.g, b.g),
        b: part(a.b, b.b),
        a: 1.,
    }
    .into()
}

/// A label in its own colour, with `more` for those that have no place.
fn label_chip(name: &str, color: &str, more: usize, cx: &App) -> AnyElement {
    let foreground = cx.theme().foreground;
    let color = theme::parse_hex_color(&format!("#{color}")).map(Hsla::from);
    let dark = cx.theme().is_dark();
    h_flex()
        .h(px(16.))
        .min_w_0()
        .max_w(px(160.))
        .px(px(3.))
        .gap_1()
        .items_center()
        .rounded(px(4.))
        .text_size(px(10.))
        .map(|chip| match color {
            Some(color) => chip
                .bg(color.opacity(if dark { 0.12 } else { 0.08 }))
                .text_color(mixed(color, foreground, if dark { 0.45 } else { 0.3 })),
            None => chip
                .bg(cx.theme().secondary)
                .text_color(cx.theme().secondary_foreground),
        })
        .child(div().min_w_0().truncate().child(name.to_string()))
        .when(more > 0, |chip| {
            chip.child(div().flex_none().child(format!("+{more}")))
        })
        .into_any_element()
}

/// At most `slots` labels, the last saying how many more there are.
fn label_chips<'a>(
    labels: impl ExactSizeIterator<Item = (&'a str, &'a str)>,
    slots: usize,
    cx: &App,
) -> Vec<AnyElement> {
    let count = labels.len();
    labels
        .take(slots)
        .enumerate()
        .map(|(ix, (name, color))| {
            let more = if ix + 1 == slots { count - slots } else { 0 };
            label_chip(name, color, more, cx)
        })
        .collect()
}

/// The two lines of a row, from its parts.
struct Lines {
    title: String,
    number: String,
    /// The address of a pull request, for the menu of its number.
    link: Option<String>,
    /// At the right of the first line.
    aside: Vec<AnyElement>,
    /// At the left of the second.
    meta: Vec<AnyElement>,
    waits: Option<AnyElement>,
    /// RFC 3339.
    at: String,
}

impl Lines {
    fn render(self, narrow: bool, cx: &App) -> Div {
        let muted = cx.theme().muted_foreground;
        let small = || h_flex().min_w_0().gap_1p5().text_size(px(11.));
        let title = div().min_w_0().text_sm().child(self.title);
        let number = div()
            .flex_none()
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone())
            .text_color(muted)
            .child(self.number);
        let number = match self.link {
            Some(url) => number
                .id("row-number")
                .context_menu(move |menu, window, cx| {
                    menus::fill(menu, &link_entries(&url), window, cx)
                })
                .into_any_element(),
            None => number.into_any_element(),
        };
        let aside = small()
            .flex_none()
            .ml_auto()
            .text_color(muted)
            .children(self.aside);
        let first = if narrow {
            h_flex()
                .flex_wrap()
                .gap_y_1()
                .child(title.w_full().line_clamp(2))
        } else {
            h_flex().child(title.truncate())
        };
        let when = Some(age(&self.at)).filter(|when| !when.is_empty());
        let when = when.map(|when| div().flex_none().child(when));
        let meta = small().text_color(muted).overflow_hidden();
        let end = match self.waits {
            Some(waits) if narrow => small()
                .w_full()
                .justify_between()
                .child(waits)
                .children(when),
            Some(waits) => small()
                .flex_none()
                .ml_auto()
                .pl_2()
                .gap_2()
                .child(waits)
                .children(when),
            None => small().flex_none().ml_auto().children(when),
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .child(
                first
                    .w_full()
                    .min_w_0()
                    .gap_1p5()
                    .child(number)
                    .child(aside),
            )
            .child(
                meta.w_full()
                    .when(narrow, |this| this.flex_wrap().gap_y_1())
                    .children(self.meta)
                    .child(end),
            )
    }
}

/// Who opened it: a small picture and the login.
fn author(login: &str, cx: &App) -> AnyElement {
    let login = if login.is_empty() { "ghost" } else { login };
    h_flex()
        .min_w(px(14.))
        .max_w(px(160.))
        .gap_1()
        .child(avatar(login, px(14.), None, cx))
        .child(div().min_w_0().truncate().child(login.to_string()))
        .into_any_element()
}

pub(super) fn host_name(host: PrHost) -> &'static str {
    match host {
        PrHost::GitHub => "GitHub",
        PrHost::GitLab => "GitLab",
        PrHost::Bitbucket => "Bitbucket",
        PrHost::Forgejo => "Forgejo",
        PrHost::AzureDevOps => "Azure DevOps",
        PrHost::Other => "Git",
    }
}

/// The menu of a pull request's number, as T3 Code's: copy its link or open it on its host.
pub(crate) fn link_entries(url: &str) -> Vec<Entry> {
    let host = match perihelion_git::pr_host_from_url(url) {
        PrHost::Other => "host",
        host => host_name(host),
    };
    let open = url.to_owned();
    vec![
        Entry::copy("Copy link", url.to_owned()).icon(IconName::Copy),
        Entry::new(format!("Open on {host}"))
            .run(move |_, cx| crate::pr_view::open_link(&open, cx)),
    ]
}

pub(super) fn host_icon(host: PrHost) -> IconName {
    match host {
        PrHost::GitHub => IconName::Github,
        // The icon set has no other host's mark.
        _ => IconName::GitBranch,
    }
}

impl ListPage {
    fn narrow(&self) -> bool {
        self.width > px(0.) && self.width < px(NARROW_W)
    }

    /// How many labels a row has room for.
    fn label_slots(&self) -> usize {
        match f32::from(self.width) {
            0.0..576. => 1,
            576.0..768. => 2,
            _ => 3,
        }
    }

    /// The frame of a row: its background, focus and place in the column.
    fn row(&self, id: String, name: String, selected: bool, cx: &App) -> gpui_kit::Stateful<Div> {
        let theme = cx.theme();
        let (accent, ring) = (theme.accent, theme.ring);
        h_flex()
            .id(SharedString::from(id))
            .role(Role::Button)
            .aria_label(name)
            .aria_selected(selected)
            .focusable()
            .tab_stop(true)
            .w_full()
            .min_w_0()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .focus_visible(move |style| style.border_color(ring))
            .px(px(11.))
            .py(px(9.))
            .gap_2()
            .cursor_pointer()
            .map(|this| match selected {
                true => this.bg(accent),
                false => this.hover(move |style| style.bg(accent.opacity(0.6))),
            })
    }

    pub(super) fn pr_row(&self, at: usize, line: usize, cx: &mut Context<Self>) -> AnyElement {
        let entry = &self.prs[at];
        let row = &entry.row;
        let info = &row.info;
        let number = info.number;
        let swept = self.swept(&entry.repo, number);
        let selected = swept || self.shows_pr(&entry.repo, number);
        let actions: Vec<AnyElement> = quick_actions(&info.state, info.is_draft)
            .iter()
            .filter_map(|&quick| self.quick_button(at, line, quick, swept, cx))
            .collect();
        let state = match info.state.as_str() {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ if info.is_draft => PrState::Draft,
            _ => PrState::Open,
        };
        let (icon, tone, word) = state_look(state, cx);
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let glyph = div()
            .relative()
            .flex_none()
            .self_start()
            .mt(px(3.))
            .size(px(16.))
            .child(Icon::new(icon).size(px(16.)).text_color(tone))
            .when(row.conflicting && info.state == "OPEN", |this| {
                this.child(
                    div()
                        .absolute()
                        .right(px(-4.))
                        .bottom(px(-4.))
                        .rounded_full()
                        .bg(cx.theme().background)
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size(px(12.))
                                .text_color(palette.warning),
                        ),
                )
            });
        let mut aside = Vec::new();
        if let Some(place) = self.places.get(&(key(&entry.repo), number)) {
            aside.push(
                h_flex()
                    .id(("pr-stack", line))
                    .gap_0p5()
                    .child(Icon::new(IconName::Layers).size(px(12.)))
                    .child(format!("{}/{}", place.position, place.size))
                    .tooltip(|window, cx| Tooltip::new("Place in its stack").build(window, cx))
                    .into_any_element(),
            );
        }
        if row.additions + row.deletions > 0 {
            aside.push(
                h_flex()
                    .gap_1()
                    .font_family(mono)
                    .child(
                        div()
                            .text_color(palette.added)
                            .child(format!("+{}", row.additions)),
                    )
                    .child(
                        div()
                            .text_color(palette.removed)
                            .child(format!("\u{2212}{}", row.deletions)),
                    )
                    .into_any_element(),
            );
        }
        let mut meta = Vec::new();
        // The host found it by words that no column here shows.
        let query = &self.pr_filter.query;
        if !query.is_empty() && !query.contains(':') && !says(entry, query) {
            meta.push(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .px_1()
                    .rounded_full()
                    .border_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .text_size(px(10.))
                    .child(Icon::new(IconName::Search).size(px(12.)))
                    .child("matched in the description")
                    .into_any_element(),
            );
        }
        if self.spans.hosts {
            meta.push(
                Icon::new(host_icon(entry.repo.host))
                    .size(px(12.))
                    .into_any_element(),
            );
        }
        meta.push(author(&row.author, cx));
        if self.spans.places {
            meta.push(
                div()
                    .min_w_0()
                    .truncate()
                    .child(entry.repo.path.clone())
                    .into_any_element(),
            );
        }
        let labels = row
            .labels
            .iter()
            .map(|(name, color)| (name.as_str(), color.as_str()));
        meta.extend(label_chips(labels, self.label_slots(), cx));
        let waits = waits_on(row, review_requested(entry, &self.viewers)).map(|waits| {
            let (icon, tone, word) = waits.look(&info.base_branch, cx);
            (
                word.clone(),
                h_flex()
                    .min_w_0()
                    .gap_1()
                    .child(Icon::new(icon).size(px(12.)).text_color(tone))
                    .child(div().min_w_0().truncate().child(word))
                    .into_any_element(),
            )
        });
        let (said, waits) = waits.unzip();
        let name = [word.to_string(), format!("#{number} {}", info.title)]
            .into_iter()
            .chain([entry.repo.path.clone()])
            .chain(said.map(String::from))
            .collect::<Vec<_>>()
            .join(", ");
        let lines = Lines {
            title: info.title.clone(),
            number: format!("#{number}"),
            link: Some(info.url.clone()),
            aside,
            meta,
            waits,
            at: row.updated_at.clone(),
        };
        let row = self
            .row(
                format!("pr-row:{}#{number}", key(&entry.repo)),
                name,
                selected,
                cx,
            )
            .test_support()
            .on_click(cx.listener(move |this, _, window, cx| this.pick(at, window, cx)))
            .child(glyph)
            .child(lines.render(self.narrow(), cx));
        h_flex()
            .id(("page-row-line", line))
            .w_full()
            .min_w_0()
            .items_center()
            .on_mouse_move(
                cx.listener(move |this, _: &MouseMoveEvent, _, cx| this.drag_sweep(line, cx)),
            )
            .child(div().flex_1().min_w_0().child(row))
            .children(actions)
            .into_any_element()
    }

    pub(super) fn issue_row(&self, at: usize, line: usize, cx: &mut Context<Self>) -> AnyElement {
        let entry = &self.issues[at];
        let (name, title, url, closed, state, labels, facts) = match &entry.of {
            IssueSource::Repository(_, issue) => (
                format!("#{}", issue.number),
                &issue.title,
                &issue.url,
                issue.closed,
                None,
                &issue.labels,
                &issue.facts,
            ),
            IssueSource::Tracker(issue) => (
                issue.key.clone(),
                &issue.title,
                &issue.url,
                issue.closed,
                Some(issue.state.clone()),
                &issue.labels,
                &issue.facts,
            ),
        };
        let muted = cx.theme().muted_foreground;
        let (icon, tone) = match closed {
            true => (IconName::CircleCheck, cx.theme().magenta),
            false => (IconName::CircleDot, theme::palette(cx).added),
        };
        let word = state.unwrap_or_else(|| if closed { "Closed" } else { "Open" }.to_string());
        let mut aside = Vec::new();
        if !facts.assignees.is_empty() {
            let ring = cx.theme().background;
            aside.push(
                h_flex()
                    .children(facts.assignees.iter().take(3).enumerate().map(|(ix, who)| {
                        div().when(ix > 0, |this| this.ml(px(-4.))).child(avatar(
                            who,
                            px(16.),
                            Some(ring),
                            cx,
                        ))
                    }))
                    .into_any_element(),
            );
        }
        if facts.comments > 0 {
            aside.push(
                h_flex()
                    .gap_0p5()
                    .child(Icon::new(IconName::MessageSquare).size(px(12.)))
                    .child(facts.comments.to_string())
                    .into_any_element(),
            );
        }
        let mut meta = Vec::new();
        if !facts.author.is_empty() {
            meta.push(author(&facts.author, cx));
        }
        if self.spans.places {
            meta.push(
                div()
                    .min_w_0()
                    .truncate()
                    .child(entry.place().to_string())
                    .into_any_element(),
            );
        }
        if self.width >= px(576.) {
            let colors = facts.label_colors.iter().map(String::as_str);
            let chips: Vec<_> = labels
                .iter()
                .map(String::as_str)
                .zip(colors.chain(std::iter::repeat("")))
                .collect();
            meta.extend(label_chips(chips.into_iter(), 3, cx));
        }
        let lines = Lines {
            title: title.clone(),
            number: name.clone(),
            link: None,
            aside,
            meta,
            waits: None,
            at: facts.updated_at.clone(),
        };
        let hover = SharedString::from(format!("issue-line-{line}"));
        let row = self
            .row(
                format!("issue-row:{}", entry.row_name()),
                format!("{word}, {name} {title}"),
                self.shows_issue(&entry.key()),
                cx,
            )
            .test_support()
            .on_click(cx.listener(move |this, _, window, cx| this.pick_issue(at, window, cx)))
            .child(
                div()
                    .id(("issue-state-glyph", line))
                    .flex_none()
                    .child(Icon::new(icon).size(px(16.)).text_color(tone))
                    .tooltip(move |window, cx| Tooltip::new(word.clone()).build(window, cx)),
            )
            .child(lines.render(self.narrow(), cx));
        let quiet = |button: Button| button.ghost().small().text_color(muted);
        h_flex()
            .group(hover.clone())
            .relative()
            .w_full()
            .min_w_0()
            .child(row)
            .child(
                // Over the end of the row, so a list at rest looks as it does in T3 Code.
                h_flex()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(8.))
                    .items_center()
                    .invisible()
                    .group_hover(hover, |style| style.visible())
                    .child(
                        h_flex()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().popover)
                            .child(
                                quiet(Button::new(("issue-start", line)))
                                    .icon(IconName::Play)
                                    .accessibility_label(format!("Start thread on {name}"))
                                    .tooltip("New thread that works on this issue")
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.start_from(at, cx)),
                                    ),
                            )
                            .child(
                                quiet(Button::new(("issue-open", line)))
                                    .icon(IconName::ExternalLink)
                                    .accessibility_label(format!(
                                        "Open issue {name} in the browser"
                                    ))
                                    .tooltip("Open in browser")
                                    .on_click(open_in_browser(url)),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// A heading over a line that fills the rest. A press folds its rows.
    pub(super) fn group_header(
        &self,
        label: String,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let folded = self.folded.contains(&label);
        let muted = cx.theme().muted_foreground;
        let name = label.clone();
        let (icon, title, rest) = match self.kind {
            PageKind::PullRequests => (
                match label.as_str() {
                    "Authored" => IconName::PenLine,
                    "Review requested" => IconName::Eye,
                    "Others" => IconName::Users,
                    _ => IconName::Layers,
                },
                label.clone(),
                None,
            ),
            PageKind::Issues => {
                let (icon, name, rest) = self.issue_heading(&label);
                (icon, name, Some(rest))
            }
        };
        h_flex()
            .id(SharedString::from(format!("page-group:{label}")))
            .role(Role::Button)
            .aria_label(format!("{label}, {count}"))
            .aria_expanded(!folded)
            .focusable()
            .tab_stop(true)
            .w_full()
            .pt(px(if self.kind == PageKind::Issues {
                20.
            } else {
                12.
            }))
            .pb_1()
            .px_3()
            .gap_2()
            .text_xs()
            .text_color(muted)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.folded.remove(&name) {
                    this.folded.insert(name.clone());
                }
                cx.notify();
            }))
            .child(Icon::new(icon).size(px(14.)))
            .child(div().flex_none().font_medium().child(title))
            .map(|this| match rest {
                Some(rest) => this.child(div().min_w_0().truncate().child(rest)),
                None => this
                    .child(
                        div()
                            .flex_none()
                            .text_color(muted.opacity(0.7))
                            .child(count.to_string()),
                    )
                    .child(div().flex_1().h(px(1.)).bg(cx.theme().border)),
            })
            .when(folded, |this| {
                this.child(Icon::new(IconName::ChevronRight).size(px(12.)))
            })
            .into_any_element()
    }

    pub(super) fn more_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let reading = self.pending > 0;
        h_flex()
            .w_full()
            .justify_center()
            .pt_4()
            .child(
                Button::new("page-more")
                    .outline()
                    .small()
                    .disabled(reading)
                    .loading(reading)
                    .label(match reading {
                        true => "Loading more".to_string(),
                        false => format!("Load more {}", self.kind.noun()),
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
            )
            .into_any_element()
    }

    /// Rows not read yet.
    pub(super) fn ghosts(&self, cx: &App) -> AnyElement {
        let bar = |w: f32, h: f32| {
            div()
                .h(px(h))
                .max_w_full()
                .w(px(w))
                .rounded(px(4.))
                .bg(cx.theme().muted)
        };
        v_flex()
            .w_full()
            .child(
                h_flex()
                    .px_3()
                    .pt_3()
                    .pb_2()
                    .gap_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child(format!("Loading {}\u{2026}", self.kind.noun())),
            )
            .children((0..GHOSTS).map(|ix| {
                let ix = ix as f32;
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2p5()
                    .gap_2()
                    .child(bar(16., 16.).rounded_full().flex_none())
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .child(bar(420. - 37. * (ix * 3. % 7.), 14.))
                            .child(bar(240. - 19. * (ix * 5. % 7.), 11.)),
                    )
            }))
            .into_any_element()
    }

    /// Why there are no rows: a title over a sentence, and what can be done.
    pub(super) fn empty_state(&self, narrowed: bool, cx: &mut Context<Self>) -> AnyElement {
        let noun = self.kind.noun();
        let prs = self.kind == PageKind::PullRequests;
        let query = self.query().to_string();
        let (title, text): (String, String) = if self.sources.is_empty() {
            (
                "No projects in this workspace".into(),
                format!("Add a project, and the {noun} from its repository appear here."),
            )
        } else if self.unreadable() {
            let lines: Vec<String> = self.problem_lines().map(String::from).collect();
            (format!("Couldn't read {noun}"), lines.join("\n"))
        } else if !query.is_empty() {
            (
                format!("Nothing matches \u{201c}{query}\u{201d}"),
                "The hosts were searched for it. Try fewer words, or search by number, author \
                 or branch."
                    .into(),
            )
        } else if narrowed {
            (
                if prs {
                    "Nothing under these filters".into()
                } else {
                    "No issues under these filters".into()
                },
                "Widen the state, involvement or project filter to see more.".into(),
            )
        } else {
            (
                format!("No {noun}"),
                format!(
                    "{} from every project in this workspace appear here.",
                    self.kind.title()
                ),
            )
        };
        let button =
            |id: &'static str, label: &'static str| Button::new(id).outline().small().label(label);
        v_flex()
            .id("page-empty")
            .w_full()
            .items_center()
            .py(px(72.))
            .px_4()
            .gap_1()
            .text_center()
            .child(
                Icon::new(if prs {
                    IconName::GitPullRequest
                } else {
                    IconName::CircleDot
                })
                .size(px(32.))
                .text_color(cx.theme().muted_foreground.opacity(0.5)),
            )
            .child(div().pt_3().text_sm().font_medium().child(title))
            .child(
                div()
                    .max_w(px(420.))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(text),
            )
            .child(
                h_flex()
                    .pt_3()
                    .gap_2()
                    .when(!query.is_empty(), |this| {
                        this.child(button("page-clear-search", "Clear search").on_click(
                            cx.listener(|this, _, window, cx| this.clear_search(window, cx)),
                        ))
                    })
                    .when(!self.sources.is_empty(), |this| {
                        this.child(
                            button("page-check-again", "Check again")
                                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                        )
                    }),
            )
            .into_any_element()
    }
}
