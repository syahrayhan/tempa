//! Local, temporary Find within the open conversation. Never sends a prompt,
//! queries another thread, or stores the user's query in project data.
use super::*;
use crate::find_bar::find_bar;
use gpui_kit::component::text::{CaretAffinity, RangeHighlight, RenderedText, TextViewState};
use gpui_kit::{
    Bounds, HighlightStyle, ListOffset, StyledText, Task, TextLayout, WeakEntity, canvas, size,
};
use perihelion_core::{ReplyContext, find_ranges};
use perihelion_engine::ToolCallVisibility;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

/// How many messages are searched on the UI thread; more go to the background.
const SEARCHED_AT_ONCE: usize = 64;
/// The room T3 Code leaves around a match it scrolls to.
const REVEAL_MARGIN: Pixels = px(96.);

pub(super) fn init(cx: &mut App) {
    // The key that opens it is `chat.find` in the shortcut list.
    // The PDF viewer's bar takes them the same way.
    for context in ["PerihelionThreadFind > Input", "PerihelionPdfFind > Input"] {
        cx.bind_keys(
            ["enter", "shift-enter", "escape"]
                .map(|key| KeyBinding::new(key, gpui_kit::NoAction, Some(context))),
        );
    }
}

#[derive(Default)]
struct Index {
    indexed: bool,
    /// The messages that hold the text, in order, and how many times each.
    hits: Vec<(usize, usize)>,
    /// Each searched message with the length its text had and the count, as
    /// the chat marks rows changed that only lay out anew.
    /// shortcut: a text replaced by one of the same length keeps the old count
    /// until the query changes; compare a hash if messages become editable.
    known: HashMap<ItemId, (usize, usize)>,
}

impl Index {
    fn add(&mut self, found: Found) {
        self.known.insert(found.id, (found.length, found.count));
        if found.count > 0 {
            self.hits.push((found.ix, found.count));
        }
    }

    fn total(&self) -> usize {
        self.hits.iter().map(|&(_, count)| count).sum()
    }

    /// The message and the occurrence in it at `ordinal` of all of them.
    fn nth(&self, mut ordinal: usize) -> Option<(usize, usize)> {
        for &(item, count) in &self.hits {
            if ordinal < count {
                return Some((item, ordinal));
            }
            ordinal -= count;
        }
        None
    }
}

/// What a row's text view was last marked for.
struct Mark {
    state: WeakEntity<TextViewState>,
    rendered: RenderedText,
    query: String,
    at: Option<usize>,
}

pub(super) struct Finder {
    thread: ThreadId,
    query: String,
    /// The message and which of its occurrences.
    selected: Option<(ItemId, usize)>,
    index: RefCell<Index>,
    /// Dropping it stops a search for older text.
    searching: Option<Task<()>>,
    marks: RefCell<HashMap<ItemId, Mark>>,
    /// The selected occurrence is still to be scrolled to in its row.
    reveal: Rc<Cell<bool>>,
    /// Where the texts that are not Markdown were last laid out, per message
    /// and text in it.
    layouts: Rc<RefCell<HashMap<(ItemId, usize), TextLayout>>>,
}

/// What a message shows of its text while the agent writes it, `streaming`
/// being set while a turn runs.
fn shown(item: &Item, streaming: Option<StreamingMode>) -> &str {
    match streaming {
        Some(mode)
            if item.kind == ItemKind::AssistantMessage
                && item.status == ItemStatus::InProgress
                && perihelion_engine::html_render_of(item).is_none() =>
        {
            streamed_text(mode, &item.text)
        }
        _ => &item.text,
    }
}

/// Has the list bring `line` into view, when it is not in it.
fn reveal_line(line: Bounds<Pixels>, window: &mut Window) {
    let view = window.content_mask().bounds;
    if line.top() >= view.top() && line.bottom() <= view.bottom() {
        return;
    }
    let margin = ((view.size.height - line.size.height) / 2.)
        .max(px(0.))
        .min(REVEAL_MARGIN);
    window.request_autoscroll(Bounds::from_corners(
        gpui_kit::point(line.left(), line.top() - margin),
        gpui_kit::point(line.right(), line.bottom() + margin),
    ));
}

/// What a reader sees of a message that Find covers.
enum Source {
    Shown(Vec<String>),
    Markdown(String),
}

impl Source {
    fn of(item: &Item, thread: &ThreadId, streaming: Option<StreamingMode>) -> Option<Self> {
        if item.thread_id != *thread {
            return None;
        }
        match item.kind {
            ItemKind::UserMessage => {
                let body = ReplyContext::visible_body(item)?;
                let (body, _) = crate::review_comment::split_comments(body);
                let (body, _) = references::split_references(body);
                Some(Self::Shown(vec![body.to_owned()]))
            }
            // A published page shows its own words.
            ItemKind::AssistantMessage if perihelion_engine::html_render_of(item).is_some() => {
                Some(Self::Shown(vec![item.text.clone()]))
            }
            ItemKind::AssistantMessage => Some(Self::Markdown(shown(item, streaming).to_owned())),
            ItemKind::ProposedPlan => {
                let entries: Vec<String> = item
                    .detail
                    .as_ref()
                    .and_then(|detail| detail.get("entries"))
                    .and_then(|entries| entries.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| entry.get("content")?.as_str())
                    .map(str::to_owned)
                    .collect();
                Some(Self::Shown(if entries.is_empty() {
                    vec![item.text.clone()]
                } else {
                    entries
                }))
            }
            _ => None,
        }
    }

    fn count(self, query: &str) -> usize {
        let texts = match self {
            Self::Shown(texts) => texts,
            Self::Markdown(source) => vec![perihelion_engine::visible_markdown(&source)],
        };
        texts
            .iter()
            .map(|text| find_ranges(text, query).len())
            .sum()
    }
}

/// A message to be searched, as it was when asked for.
struct Due {
    ix: usize,
    id: ItemId,
    length: usize,
    source: Source,
}

struct Found {
    ix: usize,
    id: ItemId,
    length: usize,
    count: usize,
}

impl Due {
    fn of(
        ix: usize,
        item: &Item,
        thread: &ThreadId,
        streaming: Option<StreamingMode>,
    ) -> Option<Self> {
        Some(Self {
            ix,
            id: item.id.clone(),
            length: shown(item, streaming).len(),
            source: Source::of(item, thread, streaming)?,
        })
    }

    fn search(self, query: &str) -> Found {
        Found {
            ix: self.ix,
            id: self.id,
            length: self.length,
            count: self.source.count(query),
        }
    }
}

fn counted(due: Vec<Due>, query: &str) -> Vec<Found> {
    due.into_iter().map(|due| due.search(query)).collect()
}

impl Finder {
    fn new(thread: ThreadId) -> Self {
        Self {
            thread,
            query: String::new(),
            selected: None,
            index: RefCell::default(),
            searching: None,
            marks: RefCell::default(),
            reveal: Rc::default(),
            layouts: Rc::default(),
        }
    }

    /// Whether the text changed, so a search is due.
    fn set_query(&mut self, text: &str) -> bool {
        let query = text.trim();
        if self.query == query {
            return false;
        }
        self.query = query.to_owned();
        self.selected = None;
        self.searching = None;
        *self.index.get_mut() = Index::default();
        true
    }

    fn due(&self, open: &OpenThread, streaming: Option<StreamingMode>) -> Vec<Due> {
        open.items
            .iter()
            .enumerate()
            .filter_map(|(ix, item)| Due::of(ix, item, &self.thread, streaming))
            .collect()
    }

    /// Searches again from the first message that changed.
    fn refresh(&self, open: &OpenThread, streaming: Option<StreamingMode>) {
        // A running search has its own copy; what changes meanwhile waits for it.
        if self.searching.is_some() {
            return;
        }
        let dirty = open.transcript.take_find_dirty_from();
        let mut cached = self.index.borrow_mut();
        let start = match (cached.indexed, dirty) {
            (false, _) => 0,
            (true, None) => return,
            (true, Some(start)) => start.min(open.items.len()),
        };
        let keep = cached.hits.partition_point(|&(ix, _)| ix < start);
        cached.hits.truncate(keep);
        cached.indexed = true;
        if self.query.is_empty() {
            return;
        }
        for (ix, item) in open.items.iter().enumerate().skip(start) {
            // A plan's entries change without its text.
            let known = (cached.known.get(&item.id))
                .filter(|_| item.kind != ItemKind::ProposedPlan)
                .filter(|&&(length, _)| length == shown(item, streaming).len());
            if let Some(&(_, count)) = known {
                if count > 0 {
                    cached.hits.push((ix, count));
                }
            } else if let Some(due) = Due::of(ix, item, &self.thread, streaming) {
                cached.add(due.search(&self.query));
            }
        }
    }

    /// Where the selected occurrence stands among all of them.
    fn position(&self, open: &OpenThread, index: &Index) -> Option<usize> {
        let (id, occurrence) = self.selected.as_ref()?;
        let mut before = 0;
        for &(ix, count) in &index.hits {
            if open.items.get(ix).is_some_and(|item| item.id == *id) {
                return Some(before + (*occurrence).min(count - 1));
            }
            before += count;
        }
        None
    }

    fn occurrence_in(&self, item: &ItemId) -> Option<usize> {
        self.selected
            .as_ref()
            .filter(|(id, _)| id == item)
            .map(|&(_, occurrence)| occurrence)
    }

    /// The first occurrence in `item` whose line ends below `top`, as it was
    /// last painted; `None` when all of them are above.
    fn first_below(&self, item: &Item, top: Pixels, cx: &App) -> Option<usize> {
        let markdown = item.kind == ItemKind::AssistantMessage
            && perihelion_engine::html_render_of(item).is_none();
        let mut measured = false;
        if markdown {
            let marks = self.marks.borrow();
            let Some(state) = marks.get(&item.id).and_then(|mark| mark.state.upgrade()) else {
                return Some(0);
            };
            let state = state.read(cx);
            let rendered = state.rendered_text();
            let ranges = find_ranges(rendered.as_str(), &self.query);
            // The kit places source offsets only.
            // shortcut: a match with marks inside it is passed over; map
            // rendered offsets once the kit can.
            for at in find_ranges(rendered.source(), &self.query) {
                let Some(found) = rendered.range_for_source(at.clone()) else {
                    continue;
                };
                let Some(caret) =
                    state.bounds_for_source_offset(at.start, CaretAffinity::Downstream)
                else {
                    continue;
                };
                measured = true;
                if caret.bottom() > top {
                    return Some(ranges.partition_point(|range| range.start < found.start));
                }
            }
        } else {
            let layouts = self.layouts.borrow();
            let mut seen = 0;
            let mut part = 0;
            while let Some(layout) = layouts.get(&(item.id.clone(), part)) {
                for range in find_ranges(&layout.text(), &self.query) {
                    if let Some(at) = layout.position_for_index(range.start) {
                        measured = true;
                        if at.y + layout.line_height() > top {
                            return Some(seen);
                        }
                    }
                    seen += 1;
                }
                part += 1;
            }
        }
        (!measured).then_some(0)
    }

    pub(super) fn clear_marks(&self, cx: &mut App) {
        for (_, mark) in self.marks.borrow_mut().drain() {
            if let Some(state) = mark.state.upgrade() {
                state.update(cx, |state, cx| {
                    state.clear_range_highlights(cx);
                    state.set_hit_testable(false, cx);
                });
            }
        }
    }
}

impl Workspace {
    /// How a reply still being written shows, while a turn runs.
    fn streaming_shown(&self) -> Option<StreamingMode> {
        (self.open.as_ref())
            .is_some_and(|open| open.running.is_some())
            .then_some(self.settings.streaming_mode)
    }

    pub(super) fn open_thread_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::Settings
            && let Some((view, _)) = &self.settings_view
        {
            view.update(cx, |view, cx| view.focus_search(window, cx));
            return;
        }
        if let Some(page) = self.shown_page().cloned() {
            if self.palette.is_none() && !self.chat_covered(window) {
                page.update(cx, |page, cx| page.focus_search(window, cx));
            }
            return;
        }
        let Some(open) = self
            .open
            .as_ref()
            .filter(|_| self.panel == Panel::Chat && self.palette.is_none())
        else {
            return;
        };
        if self
            .thread_find
            .as_ref()
            .is_none_or(|find| find.thread != open.thread.id)
        {
            self.thread_find = Some(Finder::new(open.thread.id.clone()));
            self.find_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.find_input
            .update(cx, |input, cx| input.focus(window, cx));
        window.dispatch_action(Box::new(gpui_kit::component::input::SelectAll), cx);
        self.apply_tool_calls();
        cx.notify();
    }

    /// The tool calls the chat shows: everything while Find is open over it.
    pub(super) fn shown_tool_calls(&self, thread: &ThreadId) -> ToolCallVisibility {
        match &self.thread_find {
            Some(find) if find.thread == *thread => ToolCallVisibility::ShowAll,
            _ => self.settings.tool_calls,
        }
    }

    fn apply_tool_calls(&self) {
        if let Some(open) = &self.open {
            open.transcript.show(self.shown_tool_calls(&open.thread.id));
        }
    }

    /// Finds `term` in the open chat with `item` as the match in view.
    pub(super) fn find_in_thread(
        &mut self,
        item: &ItemId,
        term: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_thread_find(window, cx);
        if self.thread_find.is_none() || term.is_empty() {
            return;
        }
        self.find_input.update(cx, |input, cx| {
            input.set_value(term.to_string(), window, cx)
        });
        let Some((find, open)) = self.thread_find.as_mut().zip(self.open.as_ref()) else {
            return;
        };
        find.set_query(term);
        let source = open
            .items
            .iter()
            .find(|other| other.id == *item)
            .and_then(ReplyContext::from_source);
        if let Some(source) = source {
            find.selected = Some((source.source_id.clone(), 0));
            find.reveal.set(true);
            let thread = open.thread.id.clone();
            self.smooth_scroll_to(scroll::Destination::Message { thread, source }, window, cx);
        }
        self.search_thread(window, cx);
    }

    /// The text of the bar changed.
    pub(super) fn find_typed(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .thread_find
            .as_mut()
            .is_some_and(|find| find.set_query(text))
        {
            self.search_thread(window, cx);
        }
        cx.notify();
    }

    /// Searches the whole chat, away from the UI thread when it is long.
    fn search_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let streaming = self.streaming_shown();
        let Some((find, open)) = self.thread_find.as_mut().zip(self.open.as_ref()) else {
            return;
        };
        if find.thread != open.thread.id || find.query.is_empty() {
            return;
        }
        // What changes from here on is searched again after.
        open.transcript.take_find_dirty_from();
        let due = find.due(open, streaming);
        let query = find.query.clone();
        if due.len() <= SEARCHED_AT_ONCE {
            self.searched(counted(due, &query), window, cx);
            return;
        }
        let thread = find.thread.clone();
        let task = cx.background_spawn(async move { counted(due, &query) });
        find.searching = Some(cx.spawn_in(window, async move |this, cx| {
            let found = task.await;
            this.update_in(cx, |this, window, cx| {
                if let Some(find) = &mut this.thread_find
                    && find.thread == thread
                {
                    find.searching = None;
                    this.searched(found, window, cx);
                }
            })
            .ok();
        }));
    }

    fn searched(&mut self, found: Vec<Found>, window: &mut Window, cx: &mut Context<Self>) {
        let streaming = self.streaming_shown();
        let Some((find, open)) = self.thread_find.as_mut().zip(self.open.as_ref()) else {
            return;
        };
        if find.thread != open.thread.id {
            return;
        }
        let mut index = Index {
            indexed: true,
            ..Index::default()
        };
        for found in found {
            index.add(found);
        }
        *find.index.get_mut() = index;
        find.refresh(open, streaming);
        if find.selected.is_none() {
            // The first at or below what is in view, else the first of all.
            let list = &self.transcript_scroll;
            let rows = open.transcript.sync(open, list);
            let top = list.logical_scroll_top().item_ix;
            let top = rows.entries.get(top).map_or(0, |row| row.item());
            let index = find.index.borrow();
            let mut hits = index.hits.iter().map(|&(ix, _)| ix);
            let mut hit = hits.find(|&ix| ix >= top).map(|ix| (ix, 0));
            if let Some((ix, _)) = hit
                && ix == top
            {
                hit = find
                    .first_below(&open.items[ix], list.viewport_bounds().top(), cx)
                    .map(|occurrence| (ix, occurrence))
                    .or_else(|| hits.next().map(|ix| (ix, 0)));
            }
            let hit = hit.or_else(|| index.hits.first().map(|&(ix, _)| (ix, 0)));
            drop(index);
            if let Some((ix, occurrence)) = hit {
                self.select_found(ix, occurrence, window, cx);
            }
        }
        cx.notify();
    }

    /// Selects an occurrence and brings it into view, if it is not in it.
    fn select_found(
        &mut self,
        ix: usize,
        occurrence: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((find, open)) = self.thread_find.as_mut().zip(self.open.as_ref()) else {
            return;
        };
        let id = open.items[ix].id.clone();
        find.selected = Some((id.clone(), occurrence));
        find.reveal.set(true);
        let list = &self.transcript_scroll;
        let rows = open.transcript.sync(open, list);
        let view = list.viewport_bounds();
        let in_view = rows.shows(ix)
            && rows.folded_under(ix).is_none()
            && list
                .bounds_for_item(rows.row_for(ix))
                .is_some_and(|row| row.bottom() > view.top() && row.top() < view.bottom());
        if in_view {
            // Live output must not push it away.
            let at: ListOffset = list.logical_scroll_top();
            if list.is_following_tail() {
                list.set_follow_mode(gpui_kit::FollowMode::Normal);
                list.scroll_to(at);
            }
            cx.notify();
        } else {
            let thread = open.thread.id.clone();
            self.smooth_scroll_to(scroll::Destination::Found { thread, id }, window, cx);
        }
    }

    pub(super) fn close_thread_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = self.thread_find.take() {
            find.clear_marks(cx);
        }
        self.apply_tool_calls();
        self.find_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.composer
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn step_thread_find(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        let streaming = self.streaming_shown();
        let Some((find, open)) = self.thread_find.as_mut().zip(self.open.as_ref()) else {
            return;
        };
        if find.thread != open.thread.id || self.panel != Panel::Chat || find.searching.is_some() {
            return;
        }
        find.refresh(open, streaming);
        let hit = {
            let cache = find.index.borrow();
            let n = cache.total();
            if n == 0 {
                return;
            }
            let ix = match (find.position(open, &cache), backwards) {
                (None, false) => 0,
                (None, true) => n - 1,
                (Some(i), true) => (i + n - 1) % n,
                (Some(i), false) => (i + 1) % n,
            };
            cache.nth(ix)
        };
        if let Some((ix, occurrence)) = hit {
            self.select_found(ix, occurrence, window, cx);
        }
    }

    /// Marks the matches in a drawn reply, and scrolls to the selected one.
    pub(super) fn mark_found(
        &self,
        item: &Item,
        state: &Entity<TextViewState>,
        cx: &mut Context<Self>,
    ) {
        let Some(find) = self
            .thread_find
            .as_ref()
            .filter(|find| find.thread == item.thread_id)
        else {
            return;
        };
        // Painted positions are asked for when the text to find changes.
        state.update(cx, |state, cx| state.set_hit_testable(true, cx));
        let rendered = state.read(cx).rendered_text();
        let at = find.occurrence_in(&item.id);
        // A running scroll would move it away again.
        let reveal = at.is_some() && find.reveal.get() && self.scroll_anim.is_none();
        if !reveal
            && find.marks.borrow().get(&item.id).is_some_and(|mark| {
                mark.rendered == rendered && mark.query == find.query && mark.at == at
            })
        {
            return;
        }
        let ranges = find_ranges(rendered.as_str(), &find.query);
        let selected = at
            .zip(ranges.len().checked_sub(1))
            .map(|(at, last)| at.min(last));
        let palette = theme::palette(cx);
        state.update(cx, |state, cx| {
            let marks = ranges.iter().enumerate().map(|(i, range)| {
                let color = if selected == Some(i) {
                    palette.find_match_active
                } else {
                    palette.find_match
                };
                RangeHighlight::new(range.clone(), color)
            });
            if state.set_range_highlights(marks, cx).is_ok()
                && reveal
                && let Some(i) = selected
                && state.reveal_range(ranges[i].clone(), cx).is_ok()
            {
                find.reveal.set(false);
            }
        });
        find.marks.borrow_mut().insert(
            item.id.clone(),
            Mark {
                state: state.downgrade(),
                rendered,
                query: find.query.clone(),
                at,
            },
        );
    }

    /// `text` of a message that is not Markdown, with its matches marked. It is
    /// the message's text number `part`, and `seen` counts the matches in
    /// those above it.
    pub(super) fn found_text(
        &self,
        item: &Item,
        text: &str,
        part: usize,
        seen: &mut usize,
        cx: &App,
    ) -> AnyElement {
        let Some(find) = self
            .thread_find
            .as_ref()
            .filter(|find| find.thread == item.thread_id)
        else {
            return text.to_owned().into_any_element();
        };
        let palette = theme::palette(cx);
        let ranges = find_ranges(text, &find.query);
        let first = *seen;
        *seen += ranges.len();
        let active = (find.occurrence_in(&item.id))
            .and_then(|at| at.checked_sub(first))
            .filter(|&at| at < ranges.len());
        // A running scroll would move it away again.
        let target = active
            .filter(|_| find.reveal.get() && self.scroll_anim.is_none())
            .map(|at| ranges[at].start);
        let marks = ranges.into_iter().enumerate().map(move |(i, range)| {
            let (color, background_color) = if active == Some(i) {
                (
                    Some(palette.find_match_active_text),
                    palette.find_match_active,
                )
            } else {
                (None, palette.find_match)
            };
            (
                range,
                HighlightStyle {
                    color,
                    background_color: Some(background_color),
                    ..HighlightStyle::default()
                },
            )
        });
        let styled = StyledText::new(text.to_owned()).with_highlights(marks);
        let layout = styled.layout().clone();
        let (layouts, reveal) = (find.layouts.clone(), find.reveal.clone());
        let key = (item.id.clone(), part);
        div()
            .child(styled)
            // After the text in the same frame, so its layout stands.
            .child(
                canvas(
                    move |_, window, _| {
                        if let Some(at) = target.and_then(|at| layout.position_for_index(at)) {
                            reveal.set(false);
                            let height = layout.line_height();
                            reveal_line(Bounds::new(at, size(px(1.), height)), window);
                        }
                        layouts.borrow_mut().insert(key, layout);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0(),
            )
            .into_any_element()
    }

    /// Whether the selected match is in a row that draws no marks of its own.
    pub(super) fn find_outlines(&self, open: &OpenThread, ix: usize) -> bool {
        let item = &open.items[ix];
        self.is_find_selection(&open.thread.id, &item.id)
            && perihelion_engine::html_render_of(item).is_some()
    }

    pub(super) fn finds_in(&self, thread: &ThreadId) -> bool {
        (self.thread_find.as_ref()).is_some_and(|find| find.thread == *thread)
    }

    pub(super) fn is_find_selection(&self, thread: &ThreadId, id: &ItemId) -> bool {
        self.thread_find
            .as_ref()
            .is_some_and(|f| &f.thread == thread && f.occurrence_in(id).is_some())
    }

    pub(super) fn render_thread_find(
        &self,
        open: &OpenThread,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let find = self
            .thread_find
            .as_ref()
            .filter(|f| f.thread == open.thread.id)?;
        find.refresh(open, self.streaming_shown());
        let cache = find.index.borrow();
        let n = cache.total();
        let searching = find.searching.is_some();
        let none = !find.query.is_empty() && !searching && n == 0;
        let count = if find.query.is_empty() {
            String::new()
        } else if searching {
            "Searching…".to_owned()
        } else {
            let at = find.position(open, &cache).map_or(0, |ix| ix + 1);
            format!("{at}/{n}")
        };
        let step = |back, id: &'static str, icon, label: &'static str| {
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(icon)
                .accessibility_label(label)
                .tooltip(label)
                .disabled(n == 0)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.step_thread_find(back, window, cx)),
                )
        };
        let buttons = [
            step(
                true,
                "thread-find-prev",
                IconName::ChevronUp,
                "Previous match",
            ),
            step(
                false,
                "thread-find-next",
                IconName::ChevronDown,
                "Next match",
            ),
            Button::new("thread-find-close")
                .ghost()
                .xsmall()
                .icon(IconName::X)
                .accessibility_label("Close find")
                .tooltip("Close find")
                .on_click(cx.listener(|this, _, window, cx| this.close_thread_find(window, cx))),
        ];
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .key_context("PerihelionThreadFind")
                .capture_key_down(cx.listener(
                    |this, event: &gpui_kit::KeyDownEvent, window, cx| {
                        let mods = event.keystroke.modifiers;
                        if this.find_input.read(cx).is_composing()
                            || mods.control
                            || mods.platform
                            || mods.alt
                            || mods.function
                        {
                            return;
                        }
                        let typing = this.find_input.focus_handle(cx).is_focused(window);
                        match event.keystroke.key.as_str() {
                            // On a button it presses that button.
                            "enter" if typing => this.step_thread_find(mods.shift, window, cx),
                            "escape" => this.close_thread_find(window, cx),
                            _ => return,
                        }
                        cx.stop_propagation();
                    },
                ))
                .child(find_bar(
                    "Find in thread",
                    &self.find_input,
                    (count.into(), none),
                    buttons,
                    crate::find_bar::GAP,
                    cx,
                ))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, test::TestWindowExt as _};

    fn item(thread: &ThreadId, kind: ItemKind, text: String, stamp: i64) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: thread.clone(),
            kind,
            text,
            status: ItemStatus::Completed,
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            run_status: None,
            detail: None,
            created_at: stamp,
        }
    }

    #[gpui_kit::test]
    fn find_covers_the_text_of_a_published_page_and_selects_it(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(root.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "Visual", Isolation::ProjectRoot)
            .unwrap();
        cache_agents_for_test(&engine);
        let prompt = item(&chat.id, ItemKind::UserMessage, "Chart it".into(), 1);
        let mut page = item(
            &chat.id,
            ItemKind::AssistantMessage,
            "Visual: Sales\nQuarterly revenue by region".into(),
            2,
        );
        page.detail = Some(serde_json::json!({"html_render": {"title": "Sales", "height": 120}}));
        for entry in [&prompt, &page] {
            engine.store().insert_item(entry).unwrap();
        }
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
            app.set_reduce_motion(true);
        });
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(800.), px(680.)), |w, app| {
            let ws = app.new(|ctx| Workspace::new(engine.clone(), data.path().into(), w, ctx));
            view = Some(ws.clone());
            Root::new(ws, w, app)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, app| {
            view.update(app, |ws, ctx| ws.open_thread(&chat.id, w, ctx));
            w.render_frame(app);
            view.update(app, |ws, ctx| {
                ws.find_in_thread(&page.id, "REVENUE by", w, ctx)
            });
            w.render_frame(app);
            assert!(view.read(app).is_find_selection(&chat.id, &page.id));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn native_find_from_draft_wraps_and_keeps_reader_in_one_long_chat(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(root.path()).unwrap();
        let a = engine
            .create_thread(&project.id, "Long thread", Isolation::ProjectRoot)
            .unwrap();
        let b = engine
            .create_thread(&project.id, "Other thread", Isolation::ProjectRoot)
            .unwrap();
        cache_agents_for_test(&engine);
        let mut expected = vec![];
        for i in 0..236 {
            let (kind, body) = match i {
                0 => (ItemKind::ToolCall, "NÉEDLE hidden tool output".into()),
                1 => (
                    ItemKind::UserMessage,
                    format!(
                        "other{}NÉEDLE hidden reference",
                        perihelion_core::CHAT_REFERENCE_DIVIDER
                    ),
                ),
                2 => (ItemKind::UserMessage, "Typical NéEdLe".into()),
                233 => (
                    ItemKind::AssistantMessage,
                    format!("{}Late NÉEDLE", "Long body. ".repeat(100)),
                ),
                // One reply per prompt, so no turn has work to fold away.
                _ => (
                    if i % 2 == 0 {
                        ItemKind::UserMessage
                    } else {
                        ItemKind::AssistantMessage
                    },
                    format!("Ordinary long message {i}.").repeat(12),
                ),
            };
            let entry = item(&a.id, kind, body, i);
            if i == 2 || i == 233 {
                expected.push(entry.id.clone());
            }
            engine.store().insert_item(&entry).unwrap();
        }
        engine
            .store()
            .insert_item(&item(&b.id, ItemKind::UserMessage, "NÉEDLE".into(), 4))
            .unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
            app.set_reduce_motion(true);
        });
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(800.), px(680.)), |w, app| {
            let ws = app.new(|ctx| Workspace::new(engine.clone(), data.path().into(), w, ctx));
            view = Some(ws.clone());
            Root::new(ws, w, app)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, app| {
            view.update(app, |ws, ctx| {
                ws.open_thread(&a.id, w, ctx);
                ws.composer.update(ctx, |editor, cx| editor.focus(w, cx));
            });
            w.render_frame(app);
            w.input("untouched draft", app);
            let main = if cfg!(target_os = "macos") {
                "cmd"
            } else {
                "ctrl"
            };
            w.press(&format!("{main}-f"), app);
            w.render_frame(app);
            assert!(view.read(app).find_input.focus_handle(app).is_focused(w));
            w.input("néedLE", app);
            assert_eq!(
                view.read(app).find_input.read(app).value().as_ref(),
                "néedLE"
            );
        })
        .unwrap();
        // InputEvent::Change is delivered after the borrowed window update.
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, app| {
            w.render_frame(app);
            let list = view.read(app).transcript_scroll.clone();
            assert_eq!(view.read(app).thread_find.as_ref().unwrap().query, "néedLE");
            assert_eq!(
                view.read(app)
                    .thread_find
                    .as_ref()
                    .unwrap()
                    .index
                    .borrow()
                    .hits,
                [(2, 1), (233, 1)]
            );
            assert!(
                list.logical_scroll_top().item_ix > 200,
                "typing must not jump"
            );
            w.press("enter", app);
            w.render_frame(app);
            let ws = view.read(app);
            assert!(ws.is_find_selection(&a.id, &expected[0]));
            assert_eq!(list.logical_scroll_top().item_ix, 2);
            assert!(!list.is_following_tail());
            view.update(app, |ws, ctx| {
                let open = ws.open.as_mut().unwrap();
                let i = open.items.len();
                open.items.push(item(
                    &a.id,
                    ItemKind::AssistantMessage,
                    "néedle from new output".into(),
                    1000,
                ));
                open.transcript.changed(i);
                ctx.notify();
            });
            w.render_frame(app);
            assert_eq!(
                view.read(app)
                    .thread_find
                    .as_ref()
                    .unwrap()
                    .index
                    .borrow()
                    .hits,
                [(2, 1), (233, 1), (236, 1)]
            );
            assert_eq!(list.logical_scroll_top().item_ix, 2);
            w.click("thread-find-next", app);
            w.render_frame(app);
            assert!(view.read(app).is_find_selection(&a.id, &expected[1]));
            w.click("find-input", app);
            w.press("shift-enter", app);
            w.render_frame(app);
            assert!(view.read(app).is_find_selection(&a.id, &expected[0]));
            w.press("shift-enter", app);
            w.render_frame(app);
            let ws = view.read(app);
            assert!(
                ws.is_find_selection(&a.id, &ws.open.as_ref().unwrap().items.last().unwrap().id)
            );
            w.press("escape", app);
            w.render_frame(app);
            let ws = view.read(app);
            assert!(ws.thread_find.is_none());
            assert!(ws.composer.focus_handle(app).is_focused(w));
            assert_eq!(ws.current_draft(app).text, "untouched draft");
            assert!(engine.store().list_runs(&a.id).unwrap().is_empty());
            view.update(app, |ws, ctx| ws.open_thread(&b.id, w, ctx));
            w.render_frame(app);
            assert!(view.read(app).thread_find.is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn find_counts_and_steps_every_occurrence_a_reader_sees(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, ids, _dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        let chat = ids[0].clone();
        let prompt = item(&chat, ItemKind::UserMessage, "Fox and fox".into(), 1);
        let reply = item(
            &chat,
            ItemKind::AssistantMessage,
            "**fox** [fox](https://fox.example) `FOX`".into(),
            2,
        );
        let mut plan = item(&chat, ItemKind::ProposedPlan, "Plan".into(), 3);
        plan.detail = Some(serde_json::json!({"entries": [
            {"content": "fox trot", "status": "pending"},
            {"content": "Foxglove", "status": "pending"},
        ]}));
        let ids = [prompt.id.clone(), reply.id.clone(), plan.id.clone()];
        cx.update_window(window, |_, w, app| {
            app.set_reduce_motion(true);
            owner.update(app, |ws, cx| {
                let open = ws.open.as_mut().unwrap();
                for item in [prompt, reply, plan] {
                    open.items.push(item);
                }
                open.transcript.changed(0);
                ws.open_thread_find(w, cx);
                ws.find_typed("FOX", w, cx);
            });
            w.render_frame(app);
            let selected = |app: &mut App| {
                let find = owner.read(app).thread_find.as_ref().unwrap();
                find.selected.clone().unwrap()
            };
            let mut seen = vec![selected(app)];
            for _ in 0..7 {
                owner.update(app, |ws, cx| ws.step_thread_find(false, w, cx));
                w.render_frame(app);
                seen.push(selected(app));
            }
            let expected = [
                (0, 0),
                (0, 1),
                (1, 0),
                (1, 1),
                (1, 2),
                (2, 0),
                (2, 1),
                (0, 0),
            ]
            .map(|(ix, n)| (ids[ix].clone(), n));
            assert_eq!(seen, expected);
            let ws = owner.read(app);
            let find = ws.thread_find.as_ref().unwrap();
            assert_eq!(find.index.borrow().total(), 7);
            // The reply's text view is marked.
            assert!(find.marks.borrow().contains_key(&ids[1]));
            // Rows that only lay out anew keep their count; grown text is read again.
            owner.update(app, |ws, _| {
                let open = ws.open.as_mut().unwrap();
                let find = ws.thread_find.as_ref().unwrap();
                open.transcript.changed(0);
                find.refresh(open, None);
                assert_eq!(find.index.borrow().total(), 7);
                let reply = open.items.iter_mut().find(|item| item.id == ids[1]);
                reply.unwrap().text.push_str(" fox");
                open.transcript.changed(0);
                find.refresh(open, None);
                assert_eq!(find.index.borrow().total(), 8);
            });
            owner.update(app, |ws, cx| ws.close_thread_find(w, cx));
            assert!(owner.read(app).thread_find.is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_bar_stands_over_the_details_card_and_escape_closes_it_from_a_button(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (owner, window, _, _dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        cx.simulate_window_resize(window, gpui_kit::size(px(1400.), px(780.)));
        cx.update_window(window, |_, w, app| {
            app.set_reduce_motion(true);
            owner.update(app, |view, cx| {
                view.settings.show_details = true;
                cx.notify();
            });
            w.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
        let top = |w: &mut Window, app: &mut App| {
            w.render_frame(app);
            w.find("details-card").bounds().top()
        };
        cx.update_window(window, |_, w, app| {
            let before = top(w, app);
            owner.update(app, |view, cx| view.open_thread_find(w, cx));
            let after = top(w, app);
            let bar = w.find("find-bar").bounds();
            assert_eq!(bar.top(), before);
            assert_eq!(bar.right(), w.find("details-card").bounds().right());
            assert!(bar.bottom() < after);
            w.press("tab", app);
            assert!(!owner.read(app).find_input.focus_handle(app).is_focused(w));
            w.press("escape", app);
            assert_eq!(top(w, app), before);
            assert!(owner.read(app).thread_find.is_none());
        })
        .unwrap();
    }

    /// Where each match of the one message of the chat was last painted.
    fn painted(ws: &Workspace, app: &App) -> Vec<Bounds<Pixels>> {
        let find = ws.thread_find.as_ref().unwrap();
        let item = ws.open.as_ref().unwrap().items.last().unwrap();
        let marks = find.marks.borrow();
        if let Some(mark) = marks.get(&item.id) {
            let state = mark.state.upgrade().unwrap();
            let state = state.read(app);
            let rendered = state.rendered_text();
            return find_ranges(rendered.source(), &find.query)
                .into_iter()
                .filter_map(|at| {
                    state.bounds_for_source_offset(at.start, CaretAffinity::Downstream)
                })
                .collect();
        }
        let layouts = find.layouts.borrow();
        let mut found = Vec::new();
        let mut part = 0;
        while let Some(layout) = layouts.get(&(item.id.clone(), part)) {
            for range in find_ranges(&layout.text(), &find.query) {
                let at = layout.position_for_index(range.start).unwrap();
                found.push(Bounds::new(at, size(px(1.), layout.line_height())));
            }
            part += 1;
        }
        found
    }

    /// A message far taller than the window with the word on three of its
    /// lines, read at its end.
    fn tall_message_is_followed(kind: ItemKind, cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, ids, _dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        let lines: Vec<String> = (1..=200)
            .map(|n| match n {
                2 | 100 | 198 => format!("line {n} fox"),
                _ => format!("line {n}"),
            })
            .collect();
        let between = if kind == ItemKind::AssistantMessage {
            "\n\n"
        } else {
            "\n"
        };
        let mut message = item(&ids[0], kind, lines.join(between), 1);
        if kind == ItemKind::ProposedPlan {
            let entries: Vec<_> = lines
                .iter()
                .map(|line| serde_json::json!({"content": line, "status": "pending"}))
                .collect();
            message.detail = Some(serde_json::json!({ "entries": entries }));
        }
        let frame = |cx: &mut gpui_kit::TestAppContext| {
            for _ in 0..3 {
                cx.run_until_parked();
                cx.update_window(window, |_, w, app| w.render_frame(app))
                    .unwrap();
            }
        };
        cx.update(|app| app.set_reduce_motion(true));
        cx.update(|app| {
            owner.update(app, |ws, cx| {
                let open = ws.open.as_mut().unwrap();
                open.items.push(message);
                open.transcript.changed(0);
                cx.notify();
            })
        });
        frame(cx);
        cx.update_window(window, |_, w, app| {
            owner.update(app, |ws, cx| ws.open_thread_find(w, cx))
        })
        .unwrap();
        frame(cx);
        let offset = |cx: &mut gpui_kit::TestAppContext| {
            cx.read(|app| owner.read(app).transcript_scroll.logical_scroll_top())
        };
        // The match the reader is looking at is selected, and nothing moves.
        let end = offset(cx);
        cx.update_window(window, |_, w, app| {
            owner.update(app, |ws, cx| ws.find_typed("fox", w, cx))
        })
        .unwrap();
        frame(cx);
        let selected = |cx: &mut gpui_kit::TestAppContext| {
            cx.read(|app| {
                let find = owner.read(app).thread_find.as_ref().unwrap();
                find.selected.as_ref().unwrap().1
            })
        };
        assert_eq!(selected(cx), 2, "{kind:?}");
        assert_eq!(offset(cx), end, "{kind:?}");
        // Each step brings its own line into view.
        let mut offsets = Vec::new();
        for expected in [0, 1, 2] {
            cx.update_window(window, |_, w, app| {
                owner.update(app, |ws, cx| ws.step_thread_find(false, w, cx))
            })
            .unwrap();
            frame(cx);
            assert_eq!(selected(cx), expected, "{kind:?}");
            offsets.push(offset(cx).offset_in_item);
            cx.read(|app| {
                let ws = owner.read(app);
                let view = ws.transcript_scroll.viewport_bounds();
                let line = painted(ws, app)[expected];
                assert!(
                    line.top() >= view.top() && line.bottom() <= view.bottom(),
                    "{kind:?} {expected}: {line:?} outside {view:?}"
                );
            });
        }
        assert!(
            offsets[0] < offsets[1] && offsets[1] < offsets[2],
            "{kind:?} {offsets:?}"
        );
    }

    #[gpui_kit::test]
    fn a_match_deep_in_a_long_prompt_is_scrolled_to(cx: &mut gpui_kit::TestAppContext) {
        tall_message_is_followed(ItemKind::UserMessage, cx);
    }

    #[gpui_kit::test]
    fn a_match_deep_in_a_long_plan_is_scrolled_to(cx: &mut gpui_kit::TestAppContext) {
        tall_message_is_followed(ItemKind::ProposedPlan, cx);
    }

    #[gpui_kit::test]
    fn a_match_deep_in_a_long_reply_is_scrolled_to(cx: &mut gpui_kit::TestAppContext) {
        tall_message_is_followed(ItemKind::AssistantMessage, cx);
    }

    #[test]
    fn text_a_reply_does_not_show_yet_is_not_counted() {
        let chat = ThreadId::generate();
        let mut reply = item(&chat, ItemKind::AssistantMessage, "fox.\n\nfox".into(), 1);
        reply.status = ItemStatus::InProgress;
        for (streaming, count) in [
            (None, 2),
            (Some(StreamingMode::Live), 2),
            (Some(StreamingMode::Paragraphs), 1),
            (Some(StreamingMode::OnFinish), 0),
        ] {
            let due = Due::of(0, &reply, &chat, streaming).unwrap();
            assert_eq!(due.search("fox").count, count, "{streaming:?}");
        }
    }
}
