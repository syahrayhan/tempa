//! The search in the sidebar's header, as in T3 Code: chats by their title,
//! then by what was said in them. The empty box offers the last searches.

use std::ops::Range;

use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::{FontWeight, HighlightStyle, KeyDownEvent, Point, StyledText, Task};
use perihelion_engine::palette_search::{
    Query, SearchText, ThreadSubject, rank_groups, score_thread,
};

const HISTORY_KEY: &str = "sidebar_searches";
/// How many searches are remembered.
const REMEMBERED: usize = 10;
/// How many chats are listed by their title, and message matches asked for.
const LIMIT: usize = 50;
/// Typing goes on for this long before the messages are searched.
const PAUSE: Duration = Duration::from_millis(120);

/// What was said in a chat that has the words.
struct Hit {
    item: ItemId,
    by_user: bool,
    text: SharedString,
    marks: Vec<Range<usize>>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Messages {
    Ready,
    Searching,
    Failed,
}

pub(super) struct SidebarSearch {
    pub(super) input: Entity<InputState>,
    /// What the box holds, trimmed; empty when the chats are listed.
    query: String,
    /// Whether the focus is in the header, or on the button that forgets the
    /// last searches.
    focused: bool,
    pub(super) header: gpui_kit::FocusHandle,
    forget: gpui_kit::FocusHandle,
    /// The chats to search, read when a search starts.
    subjects: Vec<(ThreadId, ProjectId, ThreadSubject)>,
    messages: Messages,
    /// The best message match of each chat, for the last text that was looked up.
    hits: Vec<(ThreadId, Hit)>,
    /// The chats listed, with the place of the hit that listed them.
    found: Vec<(ThreadId, Option<usize>)>,
    /// The row Enter takes, by what it shows, so a late row does not move it.
    highlight: Option<String>,
    history: Vec<String>,
    searching: Task<()>,
    /// The messages are being searched; `stale` when the chats changed since.
    looking: bool,
    stale: bool,
    _subscriptions: [Subscription; 4],
}

impl SidebarSearch {
    pub(super) fn new(engine: &Engine, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let typed = cx.subscribe(&input, |this, input, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let text = input.read(cx).value().trim().to_owned();
                this.search_sidebar(text, cx);
            }
            InputEvent::Focus => this.sidebar_search_focused(true, cx),
            _ => {}
        });
        let [header, forget] = [(); 2].map(|()| cx.focus_handle());
        // The one listens where the focus went when it leaves the other.
        let left = [(&header, forget.clone()), (&forget, header.clone())].map(|(from, other)| {
            cx.on_focus_out(from, window, move |this, _, window, cx| {
                let stays = window.is_window_active() && other.contains_focused(window, cx);
                this.sidebar_search_focused(stays, cx);
            })
        });
        let [header_left, forget_left] = left;
        let changed = cx.observe_self(|this, cx| {
            let search = &this.sidebar_search;
            if search.stale && !search.looking {
                this.search_messages(cx);
            }
        });
        let saved = engine.store().get_setting(HISTORY_KEY).ok().flatten();
        Self {
            input,
            query: String::new(),
            focused: false,
            header,
            forget,
            subjects: Vec::new(),
            messages: Messages::Ready,
            hits: Vec::new(),
            found: Vec::new(),
            highlight: None,
            history: saved
                .and_then(|saved| serde_json::from_str(&saved).ok())
                .unwrap_or_default(),
            searching: Task::ready(()),
            looking: false,
            stale: false,
            _subscriptions: [typed, header_left, forget_left, changed],
        }
    }

    fn is_searching(&self) -> bool {
        !self.query.is_empty()
    }

    /// A single letter is looked for in the titles alone.
    fn reads_messages(&self) -> bool {
        self.query.chars().take(2).count() == 2
    }

    /// Whether the last searches take the place of the list.
    fn offers_history(&self) -> bool {
        self.focused && !self.is_searching() && !self.history.is_empty()
    }

    /// Whether something else than the chats' list is on screen.
    pub(super) fn covers_list(&self) -> bool {
        self.is_searching() || self.offers_history()
    }

    fn rows(&self) -> Vec<&str> {
        if self.is_searching() {
            self.found.iter().map(|(id, _)| id.as_str()).collect()
        } else {
            self.history.iter().map(String::as_str).collect()
        }
    }

    /// The row Enter takes. The first result stands in for a missing one; the
    /// last searches have no such row.
    fn lit(&self) -> Option<usize> {
        let rows = self.rows();
        let at = self
            .highlight
            .as_deref()
            .and_then(|lit| rows.iter().position(|row| *row == lit));
        at.or_else(|| (self.is_searching() && !rows.is_empty()).then_some(0))
    }
}

/// `query` first, then the others without it.
fn remember(history: &[String], query: &str) -> Vec<String> {
    let others = history.iter().filter(|other| *other != query).cloned();
    std::iter::once(query.to_owned())
        .chain(others)
        .take(REMEMBERED)
        .collect()
}

impl Workspace {
    fn sidebar_search_focused(&mut self, focused: bool, cx: &mut Context<Self>) {
        self.sidebar_search.focused = focused;
        if self.sidebar_search.query.is_empty() {
            self.sidebar_search.highlight = None;
        }
        cx.notify();
    }

    fn search_sidebar(&mut self, text: String, cx: &mut Context<Self>) {
        if text == self.sidebar_search.query {
            return;
        }
        let started = !self.sidebar_search.is_searching();
        self.sidebar_search.query = text;
        self.sidebar_search.highlight = None;
        self.areas.list_scroll.set_offset(Point::default());
        if self.sidebar_search.reads_messages() {
            self.sidebar_search.messages = Messages::Searching;
            self.search_messages(cx);
        } else {
            self.sidebar_search.hits.clear();
            self.sidebar_search.messages = Messages::Ready;
            self.sidebar_search.searching = Task::ready(());
            self.sidebar_search.looking = false;
            self.sidebar_search.stale = false;
        }
        if !self.sidebar_search.is_searching() {
            self.sidebar_search.subjects.clear();
            self.sidebar_search.found.clear();
            cx.notify();
            return;
        }
        if started {
            self.sidebar_search.subjects = self.search_subjects();
        }
        self.rank_sidebar_search();
        cx.notify();
    }

    /// Looks for the text in what was said in the chats that no title found,
    /// in place of an earlier look. The old matches stay until then.
    fn search_messages(&mut self, cx: &mut Context<Self>) {
        self.sidebar_search.looking = true;
        self.sidebar_search.searching = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let asked = this.update(cx, |this, _| {
                this.sidebar_search.stale = false;
                let search = &this.sidebar_search;
                let titled: HashSet<_> = search
                    .found
                    .iter()
                    .filter(|(_, hit)| hit.is_none())
                    .map(|(id, _)| id)
                    .collect();
                let rest: HashSet<ThreadId> = this
                    .searched_chats()
                    .into_iter()
                    .filter(|(id, ..)| !titled.contains(id))
                    .map(|(id, ..)| id.clone())
                    .collect();
                (this.engine.clone(), search.query.clone(), rest)
            });
            let Ok((engine, query, rest)) = asked else {
                return;
            };
            let hits = cx
                .background_spawn(async move {
                    engine.search_messages(&query, LIMIT, |id| rest.contains(id))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let search = &mut this.sidebar_search;
                search.looking = false;
                search.messages = match hits {
                    Ok(_) => Messages::Ready,
                    Err(_) => Messages::Failed,
                };
                let hits = hits.unwrap_or_default().into_iter().map(|hit| {
                    let (text, marks) = crate::command_palette::marked(&hit.snippet);
                    let found = Hit {
                        item: hit.item.id,
                        by_user: hit.item.kind == ItemKind::UserMessage,
                        text: text.into(),
                        marks,
                    };
                    (hit.item.thread_id, found)
                });
                search.hits = hits.collect();
                this.rank_sidebar_search();
                cx.notify();
            });
        });
    }

    fn search_subjects(&self) -> Vec<(ThreadId, ProjectId, ThreadSubject)> {
        let chats = self.projects.iter().flat_map(|entry| {
            // The project's name, as it is shown on the row.
            let project = SearchText::new(if entry.scratch {
                ""
            } else {
                &entry.project.name
            });
            entry
                .threads
                .iter()
                .map(move |thread| (thread, project.clone()))
        });
        let mut subjects: Vec<_> = chats
            .filter(|(thread, _)| !self.is_unsent(thread))
            .map(|(thread, project)| {
                let branch = thread.branch.as_deref().unwrap_or_default();
                let subject = ThreadSubject {
                    title: SearchText::new(&thread.title),
                    branch: SearchText::new(branch.strip_prefix("perihelion/").unwrap_or(branch)),
                    project,
                    activity_at: thread.updated_at,
                    pinned: self.thread_flags(thread).pinned,
                };
                (thread.id.clone(), thread.project_id.clone(), subject)
            })
            .collect();
        subjects.sort_by_key(|(_, _, subject)| std::cmp::Reverse(subject.activity_at));
        subjects
    }

    /// The chats of the projects the sidebar lists.
    fn searched_chats(&self) -> Vec<&(ThreadId, ProjectId, ThreadSubject)> {
        let scope: Vec<_> = self
            .scoped_projects()
            .into_iter()
            .map(|entry| &entry.project.id)
            .collect();
        let in_scope = |project: &ProjectId| scope.is_empty() || scope.contains(&project);
        let subjects = self.sidebar_search.subjects.iter();
        subjects
            .filter(|(_, project, _)| in_scope(project))
            .collect()
    }

    /// Lists the chats again after the text, the matches, the filter or the
    /// chats changed.
    fn rank_sidebar_search(&mut self) {
        let Some(query) = Query::new(&self.sidebar_search.query) else {
            self.sidebar_search.found.clear();
            return;
        };
        let search = &self.sidebar_search;
        let listed = self.searched_chats();
        let now = now_ms();
        let ranked = rank_groups(&[(listed.len(), LIMIT)], |_, row, typos| {
            score_thread(&query, &listed[row].2, now, typos)
        });
        let mut found: Vec<(ThreadId, Option<usize>)> = ranked
            .into_iter()
            .flat_map(|(_, rows)| rows)
            .map(|(row, _)| (listed[row].0.clone(), None))
            .collect();
        for (at, (id, _)) in search.hits.iter().enumerate() {
            if listed.iter().any(|(other, ..)| other == id)
                && found.iter().all(|(other, _)| other != id)
            {
                found.push((id.clone(), Some(at)));
            }
        }
        found.truncate(LIMIT);
        self.sidebar_search.found = found;
    }

    /// Takes over what changed about the chats while a search is open. The
    /// messages are searched again once the window is told of the change.
    pub(super) fn refresh_sidebar_search(&mut self) {
        if self.sidebar_search.is_searching() {
            self.sidebar_search.subjects = self.search_subjects();
            self.sidebar_search.stale = self.sidebar_search.reads_messages();
            self.rank_sidebar_search();
        }
    }

    /// Puts `text` in the box, which keeps the focus.
    fn set_sidebar_search(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_search.input.update(cx, |input, cx| {
            input.set_value(text.to_owned(), window, cx);
            input.focus(window, cx);
        });
        self.search_sidebar(text.to_owned(), cx);
    }

    fn keep_searches(&mut self, history: Vec<String>) {
        self.sidebar_search.history = history;
        let saved = serde_json::to_string(&self.sidebar_search.history).expect("a list of texts");
        if let Err(error) = self.engine.store().set_setting(HISTORY_KEY, &saved) {
            self.fail("Couldn't remember the search", error);
        }
    }

    fn remember_search(&mut self) {
        if self.sidebar_search.is_searching() {
            let history = remember(&self.sidebar_search.history, &self.sidebar_search.query);
            self.keep_searches(history);
        }
    }

    fn clear_sidebar_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_search();
        self.set_sidebar_search("", window, cx);
    }

    /// Opens a result; one listed for a message opens find on it. The search
    /// stays, and so does the focus in its box.
    fn open_found(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, hit)) = self.sidebar_search.found.get(at).cloned() else {
            return;
        };
        self.remember_search();
        let hit = hit.map(|hit| {
            let hit = &self.sidebar_search.hits[hit].1;
            let term = hit
                .marks
                .first()
                .map(|mark| hit.text[mark.clone()].to_owned());
            (hit.item.clone(), term.unwrap_or_default())
        });
        self.selection.clear();
        self.open_thread(&id, window, cx);
        match hit {
            Some((item, term)) => self.find_in_thread(&item, &term, window, cx),
            None => self
                .sidebar_search
                .input
                .update(cx, |input, cx| input.focus(window, cx)),
        }
    }

    pub(super) fn sidebar_search_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.sidebar_search.input.read(cx);
        if input.is_composing() || event.keystroke.modifiers.modified() {
            return;
        }
        let searching = self.sidebar_search.is_searching();
        let key = event.keystroke.key.as_str();
        if !self.sidebar_search.covers_list() && key != "escape" {
            return;
        }
        // Enter on the button in the box presses that button.
        let boxed = input.focus_handle(cx).is_focused(window);
        if key == "enter" && !boxed {
            return;
        }
        let rows = self.sidebar_search.rows();
        let (count, lit) = (rows.len(), self.sidebar_search.lit());
        match key {
            "escape" if searching => self.clear_sidebar_search(window, cx),
            "escape" => self.areas.sidebar.focus(window, cx),
            key @ ("up" | "down") if count > 0 => {
                let next = match (lit, key) {
                    (None, "up") => count - 1,
                    (None, _) => 0,
                    (Some(at), "up") => (at + count - 1) % count,
                    (Some(at), _) => (at + 1) % count,
                };
                self.sidebar_search.highlight = Some(rows[next].to_owned());
                self.areas.list_scroll.scroll_to_item(next);
                self.sidebar_search
                    .input
                    .update(cx, |input, cx| input.focus(window, cx));
            }
            "enter" => match lit {
                Some(at) if searching => self.open_found(at, window, cx),
                Some(at) => {
                    let query = self.sidebar_search.history[at].clone();
                    self.set_sidebar_search(&query, window, cx);
                }
                None => self.remember_search(),
            },
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn light_search_row(&mut self, row: &str, cx: &mut Context<Self>) {
        let lit = self.sidebar_search.lit();
        if lit.is_none_or(|at| self.sidebar_search.rows()[at] != row) {
            self.sidebar_search.highlight = Some(row.to_owned());
            cx.notify();
        }
    }

    /// A line of the results or of the last searches.
    fn search_row(
        &self,
        id: impl Into<gpui_kit::ElementId>,
        name: String,
        label: SharedString,
        lit: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let active = cx.theme().sidebar_accent;
        h_flex()
            .id(id)
            .role(gpui_kit::Role::ListBoxOption)
            .aria_label(label)
            .aria_selected(lit)
            .w_full()
            .flex_none()
            .min_h(px(36.))
            .px_2p5()
            .py_1()
            .gap_2p5()
            .rounded(cx.theme().radius)
            .text_sm()
            .cursor_pointer()
            .when(lit, |row| row.bg(active))
            // The box keeps the focus.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_mouse_move(cx.listener(move |this, _, _, cx| this.light_search_row(&name, cx)))
    }

    fn render_found(
        &self,
        at: usize,
        (thread, project): (&Thread, &Project),
        hit: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(rename) = self.render_rename(thread, "found", cx) {
            return rename;
        }
        let muted = theme::palette(cx).sidebar_muted;
        let palette = theme::palette(cx);
        let flags = self.thread_flags(thread);
        let open = self.open.as_ref().map(|open| &open.thread.id) == Some(&thread.id);
        let lit = self.sidebar_search.lit() == Some(at);
        let quiet = flags.settled && !open && !lit;
        let said = hit.map(|hit| {
            let hit = &self.sidebar_search.hits[hit].1;
            let mark = HighlightStyle {
                color: Some(palette.accent),
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            };
            let marks: Vec<_> = hit.marks.iter().map(|at| (at.clone(), mark)).collect();
            let (who, color) = if hit.by_user {
                ("You:", palette.info)
            } else {
                ("Agent:", palette.added)
            };
            h_flex()
                .min_w_0()
                .gap_1()
                .text_xs()
                .text_color(muted)
                .child(div().flex_none().text_color(color).child(who))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(StyledText::new(hit.text.clone()).with_highlights(marks)),
                )
        });
        let label = format!("{}, {}", thread.title, project.name);
        let (owner, id) = (cx.weak_entity(), thread.id.clone());
        self.search_row(
            SharedString::from(format!("found-{}", thread.id)),
            thread.id.to_string(),
            label.into(),
            lit || open,
            cx,
        )
        .on_click(cx.listener(move |this, _, window, cx| this.open_found(at, window, cx)))
        .child(
            identity::project_tile(&project.name, self.project_icon(&project.id), 16., cx)
                .when(quiet, |tile| tile.opacity(0.4)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_2p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .when(!flags.settled, |title| title.font_medium())
                                .when(quiet, |title| title.text_color(muted))
                                .child(thread.title.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(muted.opacity(0.7))
                                .child(age(now_ms(), thread.updated_at)),
                        ),
                )
                .children(said),
        )
        .context_menu(move |menu, window, cx| {
            Self::thread_menu(menu, &owner, &id, flags, false, window, cx)
        })
        .into_any_element()
    }

    fn render_past_search(&self, at: usize, query: &str, cx: &mut Context<Self>) -> AnyElement {
        let lit = self.sidebar_search.lit() == Some(at);
        let text = query.to_owned();
        self.search_row(
            ("past-search", at),
            text.clone(),
            text.clone().into(),
            lit,
            cx,
        )
        .on_click(
            cx.listener(move |this, _, window, cx| this.set_sidebar_search(&text, window, cx)),
        )
        .child(div().flex_1().min_w_0().truncate().child(query.to_owned()))
        .child(
            Icon::new(IconName::ArrowUpLeft)
                .size(px(14.))
                .when(!lit, |icon| icon.opacity(0.6)),
        )
        .into_any_element()
    }

    /// The results or the last searches, when they take the place of the list.
    pub(super) fn render_sidebar_results(&self, cx: &mut Context<Self>) -> Option<Vec<AnyElement>> {
        let search = &self.sidebar_search;
        if search.offers_history() {
            let past = search.history.iter().enumerate();
            let mut rows: Vec<_> = past
                .map(|(at, query)| self.render_past_search(at, query, cx))
                .collect();
            rows.push(
                h_flex()
                    .mt_2()
                    .track_focus(&search.forget)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .child(
                        Button::new("clear-searches")
                            .ghost()
                            .xsmall()
                            .label("Clear search history")
                            .text_color(theme::palette(cx).sidebar_muted)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.keep_searches(Vec::new());
                                this.set_sidebar_search("", window, cx);
                            })),
                    )
                    .into_any_element(),
            );
            return Some(rows);
        }
        if !search.is_searching() {
            return None;
        }
        let chats: HashMap<&ThreadId, (&Thread, &Project)> = self
            .projects
            .iter()
            .flat_map(|entry| entry.threads.iter().map(|thread| (thread, &entry.project)))
            .map(|(thread, project)| (&thread.id, (thread, project)))
            .collect();
        let rows: Vec<_> = search
            .found
            .iter()
            .enumerate()
            .filter_map(|(at, (id, hit))| Some(self.render_found(at, *chats.get(id)?, *hit, cx)))
            .collect();
        if !rows.is_empty() {
            return Some(rows);
        }
        let status = match search.messages {
            Messages::Searching => "Searching messages…",
            Messages::Failed => "Couldn't search messages",
            Messages::Ready => "No chats found",
        };
        Some(vec![
            div()
                .id("no-chats-found")
                .test_support()
                .role(gpui_kit::Role::Status)
                .px_2()
                .py_6()
                .text_center()
                .text_xs()
                .text_color(theme::palette(cx).sidebar_muted)
                .child(status)
                .into_any_element(),
        ])
    }

    /// The box itself.
    pub(super) fn render_search_box(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = theme::palette(cx).sidebar_muted;
        let searching = self.sidebar_search.is_searching();
        div()
            .flex_1()
            .min_w_0()
            .capture_key_down(cx.listener(Self::sidebar_search_key))
            .child(
                // `Input::h` only sizes multi-line inputs and shadows
                // `Styled::h`, so set the height through the trait.
                gpui_kit::Styled::h(
                    Input::new(&self.sidebar_search.input)
                        .appearance(false)
                        .text_color(cx.theme().sidebar_foreground)
                        .px_2()
                        .prefix(Icon::new(IconName::Search).small().text_color(muted))
                        .when(searching, |input| {
                            input.suffix(
                                Button::new("clear-search")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::X).size(px(12.)))
                                    .accessibility_label("Clear search")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.clear_sidebar_search(window, cx)
                                    })),
                            )
                        }),
                    px(32.),
                ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    fn type_in(
        cx: &mut TestAppContext,
        (owner, window): (&Entity<Workspace>, AnyWindowHandle),
        text: &str,
    ) {
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.set_sidebar_search(text, window, cx);
            });
            window.render_frame(app);
        })
        .unwrap();
        cx.executor().advance_clock(PAUSE * 2);
        cx.run_until_parked();
    }

    fn press(cx: &mut TestAppContext, window: AnyWindowHandle, keys: &[&str]) {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            for key in keys {
                window.press(key, app);
                window.render_frame(app);
            }
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn say(
        cx: &mut TestAppContext,
        owner: &Entity<Workspace>,
        chat: &ThreadId,
        kind: ItemKind,
        text: &str,
    ) {
        let said = Item {
            id: ItemId::generate(),
            thread_id: chat.clone(),
            kind,
            text: text.into(),
            status: ItemStatus::Completed,
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            run_status: None,
            detail: None,
            created_at: 1,
        };
        owner.update(cx, |view, cx| {
            view.engine.store().insert_item(&said).unwrap();
            view.reload_projects();
            cx.notify();
        });
    }

    fn found(cx: &mut TestAppContext, owner: &Entity<Workspace>) -> Vec<(ThreadId, bool)> {
        owner.read_with(cx, |view, _| {
            let found = view.sidebar_search.found.iter();
            found.map(|(id, hit)| (id.clone(), hit.is_some())).collect()
        })
    }

    fn open(cx: &mut TestAppContext, owner: &Entity<Workspace>) -> ThreadId {
        owner.read_with(cx, |view, _| view.open.as_ref().unwrap().thread.id.clone())
    }

    #[gpui_kit::test]
    fn titles_come_first_then_messages_and_enter_opens(cx: &mut TestAppContext) {
        let titles = [
            "Fix the login",
            "Login page colours",
            "Release notes",
            "Other",
        ];
        let (owner, window, ids, _dirs) = window_with_chats(cx, &titles);
        let at = (&owner, window);
        use ItemKind::{AssistantMessage, CommandExecution};
        say(cx, &owner, &ids[2], AssistantMessage, "The login is said");
        say(cx, &owner, &ids[0], AssistantMessage, "login login");
        say(cx, &owner, &ids[3], CommandExecution, "last login: today");
        type_in(cx, at, "login");
        let rows = found(cx, &owner);
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(rows[..2].iter().all(|(id, hit)| !hit && *id != ids[2]));
        assert_eq!(rows[2], (ids[2].clone(), true), "found by what was said");

        // Up from the first goes to the last, which opens find on the words.
        press(cx, window, &["up", "enter"]);
        assert_eq!(open(cx, &owner), ids[2]);
        owner.read_with(cx, |view, cx| {
            assert_eq!(view.find_input.read(cx).value(), "login");
            assert!(view.sidebar_search.is_searching(), "the search stays");
            assert_eq!(view.sidebar_search.history, ["login"]);
        });

        // Enter on the button that clears the search clears it.
        cx.update_window(window, |_, window, app| {
            let input = owner.read(app).sidebar_search.input.clone();
            input.update(app, |input, cx| input.focus(window, cx));
        })
        .unwrap();
        let on_button = (0..4).any(|_| {
            press(cx, window, &["tab"]);
            cx.update_window(window, |_, window, _| {
                let button = window.try_find("clear-search");
                button.is_some_and(|button| button.focused() == Some(true))
            })
            .unwrap()
        });
        assert!(on_button);
        press(cx, window, &["enter"]);
        owner.read_with(cx, |view, _| assert!(!view.sidebar_search.is_searching()));
        assert_eq!(open(cx, &owner), ids[2]);
        type_in(cx, at, "login");

        // A chat that is gone leaves the results.
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.remove_thread(ids[2].clone(), false, window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(found(cx, &owner).len(), 2);

        type_in(cx, at, "nothing has this");
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("no-chats-found").is_some());
        })
        .unwrap();
        // Until somebody says it.
        let id = &ids[3];
        say(cx, &owner, id, AssistantMessage, "now nothing has this");
        cx.executor().advance_clock(PAUSE * 2);
        cx.run_until_parked();
        assert_eq!(found(cx, &owner), [(id.clone(), true)]);
    }

    #[gpui_kit::test]
    fn the_empty_box_offers_the_last_searches(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let at = (&owner, window);
        cx.update_window(window, |_, window, _| window.activate_window())
            .unwrap();
        for text in ["one", "two", "one"] {
            type_in(cx, at, text);
            press(cx, window, &["escape"]);
        }
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                assert_eq!(view.sidebar_search.history, ["one", "two"]);
                assert!(view.sidebar_search.offers_history());
                let kept = SidebarSearch::new(&view.engine, window, cx).history;
                assert_eq!(kept, ["one", "two"]);
            });
        })
        .unwrap();
        press(cx, window, &["down", "down", "enter"]);
        assert_eq!(found(cx, &owner), [(ids[1].clone(), false)]);
        // Twice Escape: the search, then the box.
        press(cx, window, &["escape", "escape"]);
        owner.read_with(cx, |view, _| {
            assert!(!view.sidebar_search.covers_list());
            assert_eq!(view.visible_threads(), ids);
        });

        // Tab goes through the header to the button that forgets them.
        type_in(cx, at, "");
        let on_button = (0..8).any(|_| {
            press(cx, window, &["tab"]);
            cx.update_window(window, |_, window, _| {
                let button = window.try_find("clear-searches");
                button.is_some_and(|button| button.focused() == Some(true))
            })
            .unwrap()
        });
        assert!(on_button);
        press(cx, window, &["enter"]);
        let in_box = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, app| {
                let input = &owner.read(app).sidebar_search.input;
                input.focus_handle(app).is_focused(window)
            })
            .unwrap()
        };
        owner.read_with(cx, |view, _| {
            assert!(view.sidebar_search.history.is_empty())
        });
        assert!(in_box(cx));
        press(cx, window, &["escape"]);
        assert!(
            !in_box(cx),
            "Escape leaves the box with nothing to offer too"
        );
    }

    #[test]
    fn ten_searches_are_remembered_each_once() {
        let mut history = Vec::new();
        for n in 0..12 {
            history = remember(&history, &n.to_string());
        }
        history = remember(&history, "5");
        assert_eq!(
            history,
            ["5", "11", "10", "9", "8", "7", "6", "4", "3", "2"]
        );
    }
}
