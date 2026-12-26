//! Map history items to variable-height GPUI list rows. A folded trace costs one
//! row regardless of how many steps it contains. Only data changes rebuild the
//! index; scrolling reuses it and asks GPUI to render the visible rows.
use super::*;
use std::cell::{Cell, RefCell};

use gpui_kit::component::text::TextViewState;
use perihelion_engine::ToolCallVisibility;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Row {
    Item(usize),
    Indented(usize),
    Header {
        start: usize,
        end: usize,
        folded: bool,
    },
    /// The work of a finished turn: everything before its last reply, which
    /// is item `end`.
    Fold {
        start: usize,
        end: usize,
        folded: bool,
    },
    /// How long the running turn has been going, below its prompt.
    Working {
        prompt: usize,
    },
}

impl Row {
    pub fn item(self) -> usize {
        match self {
            Self::Item(i) | Self::Indented(i) | Self::Working { prompt: i } => i,
            Self::Header { start, .. } | Self::Fold { start, .. } => start,
        }
    }

    /// Whether this row draws `item` or hides it in a fold.
    fn covers(self, item: usize) -> bool {
        match self {
            Self::Item(i) | Self::Indented(i) => i == item,
            Self::Header { start, end, .. } | Self::Fold { start, end, .. } => {
                (start..end).contains(&item)
            }
            Self::Working { .. } => false,
        }
    }
}

#[derive(Default)]
pub(super) struct Rows {
    pub entries: Vec<Row>,
    pub markers: Vec<usize>,
    pub bookmarked: Vec<usize>,
    /// Items "Tool calls in chat" leaves out, decided when the rows are built.
    hidden: Vec<bool>,
}

/// What a finished turn keeps in sight besides its last reply.
fn stays_out_of_fold(item: &Item) -> bool {
    matches!(
        item.kind,
        ItemKind::Error | ItemKind::HandoffMarker | ItemKind::ProposedPlan | ItemKind::Question
    ) || perihelion_engine::html_render_of(item).is_some()
}

impl Rows {
    fn new(
        items: &[Item],
        running: bool,
        expanded: &HashSet<ItemId>,
        shown: ToolCallVisibility,
        revealed: Option<&ItemId>,
    ) -> Self {
        let mut hidden = perihelion_engine::hidden_items(items, shown, running);
        if let Some(at) = revealed.and_then(|id| items.iter().position(|item| item.id == *id)) {
            hidden[at] = false;
        }
        let mut rows = Self {
            entries: Vec::new(),
            markers: markers::marker_positions(items),
            bookmarked: Vec::new(),
            hidden,
        };
        let prompts: Vec<usize> = (0..items.len())
            .filter(|&i| items[i].kind == ItemKind::UserMessage)
            .collect();
        rows.push_steps(
            items,
            0..prompts.first().copied().unwrap_or(items.len()),
            running,
            expanded,
        );
        for (nth, &prompt) in prompts.iter().enumerate() {
            let start = prompt + 1;
            let end = prompts.get(nth + 1).copied().unwrap_or(items.len());
            let latest = end == items.len();
            rows.entries.push(Row::Item(prompt));
            if latest && running {
                rows.entries.push(Row::Working { prompt });
            }
            let turn = &items[start..end];
            // The latest turn stays open while it works, and after a stop so
            // the reader sees where it got to.
            let open = turn
                .iter()
                .any(|item| item.status == ItemStatus::InProgress)
                || latest
                    && (running
                        || turn
                            .iter()
                            .any(|item| item.kind == ItemKind::RunInterruptResult));
            // Images arrive as replies without text; the last words are the
            // answer, and the pictures after them stay in sight too.
            // A published page is not the answer either, but stays in sight.
            let said = |item: &Item| {
                item.kind == ItemKind::AssistantMessage
                    && perihelion_engine::html_render_of(item).is_none()
            };
            let reply = turn
                .iter()
                .rposition(|item| said(item) && !item.text.trim().is_empty())
                .or_else(|| turn.iter().rposition(said))
                .map(|ix| start + ix)
                .filter(|&reply| {
                    !open
                        // Zen keeps only answers, so there is no work to open.
                        && shown != ToolCallVisibility::Zen
                        && (start..reply)
                            .any(|i| rows.shows(i) && !stays_out_of_fold(&items[i]))
                });
            let Some(reply) = reply else {
                rows.push_steps(items, start..end, running, expanded);
                continue;
            };
            let folded = !expanded.contains(&items[reply].id);
            rows.entries.push(Row::Fold {
                start,
                end: reply,
                folded,
            });
            if folded {
                rows.entries.extend(
                    (start..reply)
                        .filter(|&i| stays_out_of_fold(&items[i]))
                        .map(Row::Item),
                );
            } else {
                rows.push_steps(items, start..reply, running, expanded);
            }
            rows.push_steps(items, reply..end, running, expanded);
        }
        rows
    }

    /// Items as they are, with long stretches of tool calls behind a header.
    fn push_steps(
        &mut self,
        items: &[Item],
        range: std::ops::Range<usize>,
        running: bool,
        expanded: &HashSet<ItemId>,
    ) {
        let shown: Vec<usize> = range.filter(|&i| self.shows(i)).collect();
        let mut cursor = 0;
        for run in trace_runs(shown.iter().map(|&i| &items[i]), TRACE_RUN_MIN) {
            self.entries
                .extend(shown[cursor..run.start].iter().copied().map(Row::Item));
            let steps = &shown[run.clone()];
            let (start, end) = (steps[0], steps[steps.len() - 1] + 1);
            let live = (running && (end..items.len()).all(|i| !self.shows(i)))
                || steps
                    .iter()
                    .any(|&i| items[i].status == ItemStatus::InProgress);
            if live {
                self.entries.extend(steps.iter().copied().map(Row::Item));
            } else {
                let folded = !expanded.contains(&items[start].id);
                self.entries.push(Row::Header { start, end, folded });
                if !folded {
                    self.entries
                        .extend(steps[1..].iter().copied().map(Row::Indented));
                }
            }
            cursor = run.end;
        }
        self.entries
            .extend(shown[cursor..].iter().copied().map(Row::Item));
    }

    /// Whether the chat draws `item`, in a row or behind a fold.
    pub fn shows(&self, item: usize) -> bool {
        !self.hidden.get(item).copied().unwrap_or(false)
    }

    /// The row that draws `item`, or the fold that hides it.
    pub fn row_for(&self, item: usize) -> usize {
        let last = self.entries.partition_point(|row| row.item() <= item);
        self.entries[..last]
            .iter()
            .rposition(|row| row.covers(item))
            .unwrap_or(last.saturating_sub(1))
    }

    /// The reply whose fold hides `item`, if one does.
    pub fn folded_under(&self, item: usize) -> Option<usize> {
        match self.entries.get(self.row_for(item)) {
            Some(Row::Fold { end, .. }) => Some(*end),
            _ => None,
        }
    }
}

impl OpenThread {
    /// Leaves a turn unfolded when it would fold away under a reader who
    /// scrolled into its work.
    pub(super) fn keep_reader_in_turn(&mut self, list: &gpui_kit::ListState) {
        if list.is_following_tail() {
            return;
        }
        let Some(shown) = self.transcript.rows.borrow().clone() else {
            return;
        };
        let Some(row) = shown.entries.get(list.logical_scroll_top().item_ix) else {
            return;
        };
        let item = row.item();
        if shown.folded_under(item).is_some() {
            return;
        }
        let next = Rows::new(
            &self.items,
            self.running.is_some(),
            &self.expanded_runs,
            self.transcript.visibility.get(),
            self.transcript.revealed.borrow().as_ref(),
        );
        if let Some(reply) = next.folded_under(item) {
            self.expanded_runs.insert(self.items[reply].id.clone());
        }
    }
}

type PendingMarkdown = Rc<RefCell<HashMap<usize, WeakEntity<TextViewState>>>>;

#[derive(Default)]
pub(super) struct Index {
    rows: RefCell<Option<Rc<Rows>>>,
    visibility: Cell<ToolCallVisibility>,
    /// A message shown though the mode leaves it out: the reader jumped to it.
    revealed: RefCell<Option<ItemId>>,
    dirty_from: Cell<Option<usize>>,
    /// Independent of GPUI layout; a new search always indexes the whole history.
    find_dirty_from: Cell<Option<usize>>,
    // Only provisional rows are tracked; the window owns the actual text state.
    pending_markdown: PendingMarkdown,
    // A row can be laid out just above the viewport, then skipped for a
    // frame because it's measured. Retain that exact parse state for the
    // wheel handoff so becoming visible doesn't start a cold parse again.
    wheel_markdown: RefCell<Option<(ItemId, Entity<TextViewState>)>>,
}

impl Index {
    pub fn new(visibility: ToolCallVisibility) -> Self {
        Self {
            visibility: Cell::new(visibility),
            ..Self::default()
        }
    }

    /// Rebuilds the rows when another set of items is to be shown.
    pub fn show(&self, visibility: ToolCallVisibility) {
        if self.visibility.replace(visibility) != visibility {
            self.revealed.take();
            self.dirty_from.set(Some(0));
        }
    }

    /// Shows `item` whatever the mode, until another is revealed or the mode
    /// changes.
    pub fn reveal(&self, item: &ItemId) {
        if self.revealed.borrow().as_ref() != Some(item) {
            *self.revealed.borrow_mut() = Some(item.clone());
            self.dirty_from.set(Some(0));
        }
    }

    pub fn retain_wheel_markdown(&self, row: usize, item: &ItemId) -> bool {
        let Some(text) = self
            .pending_markdown
            .borrow()
            .get(&row)
            .and_then(WeakEntity::upgrade)
        else {
            return false;
        };
        // A completed parse can still have a provisional height until the
        // next list layout, so use membership, not is_parsing(), here.
        *self.wheel_markdown.borrow_mut() = Some((item.clone(), text));
        true
    }

    pub fn wheel_markdown(&self, item: &ItemId) -> Option<Entity<TextViewState>> {
        self.wheel_markdown
            .borrow()
            .as_ref()
            .filter(|(held, _)| held == item)
            .map(|(_, text)| text.clone())
    }

    pub fn note_markdown(&self, row: usize, text: &Entity<TextViewState>, cx: &App) {
        let mut pending = self.pending_markdown.borrow_mut();
        if text.read(cx).is_parsing() {
            pending.insert(row, text.downgrade());
        } else {
            pending.remove(&row);
        }
    }

    pub fn take_find_dirty_from(&self) -> Option<usize> {
        self.find_dirty_from.take()
    }

    pub fn changed(&self, item: usize) {
        self.find_dirty_from.set(Some(
            self.find_dirty_from.get().map_or(item, |old| old.min(item)),
        ));
        self.dirty_from.set(Some(
            self.dirty_from.get().map_or(item, |old| old.min(item)),
        ));
    }

    pub fn sync(&self, open: &OpenThread, state: &gpui_kit::ListState) -> Rc<Rows> {
        let mut cached = self.rows.borrow_mut();
        let dirty = self.dirty_from.take();
        if let Some(rows) = &*cached
            && dirty.is_none()
        {
            return rows.clone();
        }
        // A structural edit can move an item to a different row. Any still
        // provisional row will register again when the list tries to measure it.
        self.pending_markdown.borrow_mut().clear();
        let pending = self.pending_markdown.clone();
        state.set_item_measurement_readiness(move |row, cx| {
            let mut pending = pending.borrow_mut();
            let ready = pending
                .get(&row)
                .and_then(|text| text.upgrade())
                .is_none_or(|text| !text.read(cx).is_parsing());
            if ready {
                pending.remove(&row);
            }
            ready
        });
        let mut new = Rows::new(
            &open.items,
            open.running.is_some(),
            &open.expanded_runs,
            self.visibility.get(),
            self.revealed.borrow().as_ref(),
        );
        new.bookmarked = new
            .markers
            .iter()
            .enumerate()
            .filter_map(|(marker, &i)| open.bookmarks.contains(&open.items[i].id).then_some(marker))
            .collect();
        let new = Rc::new(new);
        if let Some(old) = &*cached {
            let a = &old.entries;
            let b = &new.entries;
            let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
            let suffix = a[prefix..]
                .iter()
                .rev()
                .zip(b[prefix..].iter().rev())
                .take_while(|(x, y)| x == y)
                .count();
            if prefix + suffix != a.len() || prefix + suffix != b.len() {
                // The list jumps to the start of what is replaced. A reader
                // inside it stays at the item they were reading, or at the
                // next one when that is now hidden.
                let top = state.logical_scroll_top();
                let held = (!state.is_following_tail()
                    && (prefix..a.len() - suffix).contains(&top.item_ix))
                .then(|| a[top.item_ix]);
                state.splice(prefix..a.len() - suffix, b.len() - prefix - suffix);
                if let Some(row) = held {
                    let item = row.item();
                    let at = b
                        .iter()
                        .position(|r| *r == row)
                        .or_else(|| b.iter().position(|r| r.covers(item)))
                        .or_else(|| b.iter().position(|r| r.item() >= item))
                        .unwrap_or(b.len());
                    let same = b.get(at).is_some_and(|r| {
                        r.item() == item
                            && std::mem::discriminant(r) == std::mem::discriminant(&row)
                    });
                    state.scroll_to(gpui_kit::ListOffset {
                        item_ix: at,
                        offset_in_item: if same { top.offset_in_item } else { px(0.) },
                    });
                }
            }
            if !b.is_empty() {
                // Text may have grown without changing the row shape. Keep its
                // logical scroll anchor; do not reset the list on streaming updates.
                let start = new.row_for(dirty.unwrap_or(0));
                state.remeasure_items(start..b.len() + 1);
            }
        } else {
            // Include one footer row for working/permission/changes cards. A hint
            // makes scroll position useful before distant messages are measured.
            state.reset_with_uniform_height(new.entries.len() + 1, scroll::ROW_HINT);
            state.set_follow_mode(gpui_kit::FollowMode::Tail);
        }
        *cached = Some(new.clone());
        new
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: ItemKind) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: ThreadId::generate(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind,
            text: String::new(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        }
    }

    #[test]
    fn a_published_page_stays_in_sight_and_is_not_the_answer() {
        let mut page = item(ItemKind::AssistantMessage);
        page.detail = Some(serde_json::json!({"html_render": {"title": "Sales", "height": 300}}));
        page.text = "Visual: Sales".into();
        let mut reply = item(ItemKind::AssistantMessage);
        reply.text = "Done.".into();
        let items = [
            item(ItemKind::UserMessage),
            item(ItemKind::ToolCall),
            page,
            reply,
        ];
        let rows = Rows::new(
            &items,
            false,
            &HashSet::new(),
            ToolCallVisibility::ShowAll,
            None,
        );
        assert_eq!(
            rows.entries,
            [
                Row::Item(0),
                Row::Fold {
                    start: 1,
                    end: 3,
                    folded: true
                },
                Row::Item(2),
                Row::Item(3),
            ]
        );
    }

    /// A chat with one prompt, plenty of work and a reply, in a small window.
    fn long_turn(
        cx: &mut gpui_kit::TestAppContext,
    ) -> (
        gpui_kit::WindowHandle<gpui_kit::base::Root>,
        Entity<Workspace>,
        [tempfile::TempDir; 2],
    ) {
        let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let engine = Engine::open(dirs[0].path()).unwrap();
        let project = engine.add_project(dirs[1].path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Long turn", Isolation::ProjectRoot)
            .unwrap();
        for ix in 0..40 {
            let mut message = item(match ix {
                0 => ItemKind::UserMessage,
                _ => ItemKind::AssistantMessage,
            });
            message.thread_id = thread.id.clone();
            message.created_at = ix;
            message.text = format!("Message {ix}");
            engine.store().insert_item(&message).unwrap();
        }
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let handle = cx.open_window(gpui_kit::size(px(1100.), px(640.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, dirs[0].path().into(), window, cx));
            workspace = Some(entity.clone());
            gpui_kit::base::Root::new(entity, window, cx)
        });
        cx.run_until_parked();
        (handle, workspace.unwrap(), dirs)
    }

    #[gpui_kit::test]
    fn unfolding_a_turn_at_the_bottom_keeps_the_reader_there(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let (handle, workspace, _dirs) = long_turn(cx);
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            let ws = workspace.read(app);
            assert!(ws.transcript_scroll.is_following_tail());
            let reply = ws.open.as_ref().unwrap().items[39].id.clone();
            let fold = SharedString::from(format!("turn-fold-{reply}"));
            let before = window.find(fold.clone()).bounds();
            window.click(fold.clone(), app);
            window.render_frame(app);
            assert_eq!(window.find(fold).bounds().origin.y, before.origin.y);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_turn_that_ends_stays_open_under_its_reader(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let (handle, workspace, _dirs) = long_turn(cx);
        cx.update_window(handle.into(), |_, window, app| {
            let mut finish = |reading: bool, app: &mut App| {
                workspace.update(app, |ws, cx| {
                    let list = ws.transcript_scroll.clone();
                    let open = ws.open.as_mut().unwrap();
                    open.expanded_runs.clear();
                    open.running = Some("agent".into());
                    open.transcript.changed(0);
                    open.transcript.sync(open, &list);
                    if reading {
                        list.scroll_to(gpui_kit::ListOffset {
                            item_ix: 10,
                            offset_in_item: px(0.),
                        });
                    }
                    cx.notify();
                });
                window.render_frame(app);
                workspace.update(app, |ws, _| {
                    let open = ws.open.as_mut().unwrap();
                    open.running = None;
                    open.keep_reader_in_turn(&ws.transcript_scroll);
                    open.expanded_runs.contains(&open.items[39].id)
                })
            };
            assert!(!finish(false, app), "at the tail the work folds away");
            assert!(finish(true, app), "the work being read stays open");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn history_wheel_does_not_follow_the_tail_after_relayout(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{ScrollDelta, base::Root, point, size, test::TestWindowExt as _};

        let data = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(project_dir.path()).unwrap();
        let thread = engine
            .create_thread(
                &project.id,
                "Reader remains in history",
                Isolation::ProjectRoot,
            )
            .unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }

        let mut rail_id = SharedString::default();
        for ix in 0..64 {
            let mut message = item(if ix % 2 == 0 {
                ItemKind::UserMessage
            } else {
                ItemKind::AssistantMessage
            });
            message.thread_id = thread.id.clone();
            message.created_at = ix;
            message.text = if ix == 41 {
                (0..140)
                    .map(|block| format!("## Long reply {block}\n\nSynthetic content here.\n\n"))
                    .collect()
            } else if ix % 2 == 0 {
                format!("Prompt {ix}")
            } else {
                "An ordinary answer to the prompt.\n\n".repeat(3)
            };
            if ix == 60 {
                rail_id = format!("marker-{}", message.id).into();
            }
            engine.store().insert_item(&message).unwrap();
        }

        cx.update(gpui_kit::init);
        let mut workspace = None;
        let handle = cx.open_window(size(px(1100.), px(640.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            workspace = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let workspace = workspace.unwrap();
        let list = cx.update(|app| workspace.read(app).transcript_scroll.clone());

        cx.run_until_parked();
        let scrolled = cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert!(list.is_following_tail());
            let bottom = list.logical_scroll_top();
            let wheel = ScrollDelta::Pixels(point(px(0.), px(95.)));
            window.hover(rail_id.clone(), app);
            window.render_frame(app);
            assert_eq!(list.logical_scroll_top(), bottom, "hover does not navigate");
            for _ in 0..3 {
                window.scroll(rail_id.clone(), wheel, app);
                window.render_frame(app);
            }
            let scrolled = list.logical_scroll_top();
            assert!(scrolled.item_ix < bottom.item_ix.saturating_sub(1),
                "plain upward wheel should cross a prompt boundary: bottom={bottom:?}; scrolled={scrolled:?}");
            assert!(!list.is_following_tail());
            scrolled
        }).unwrap();

        // Relayout can bring the visible slice back into contact with the existing end.
        // This is not a new request to follow the live stream.
        cx.simulate_window_resize(handle.into(), size(px(1100.), px(1050.)));
        cx.run_until_parked();
        let resized = cx
            .update_window(handle.into(), |_, window, app| {
                window.render_frame(app);
                let resized = list.logical_scroll_top();
                assert!(resized.item_ix <= scrolled.item_ix);
                workspace.update(app, |ws, cx| {
                    let open = ws.open.as_mut().unwrap();
                    let first = open.items.len();
                    for ix in 0..6 {
                        let mut message = item(if ix % 2 == 0 {
                            ItemKind::UserMessage
                        } else {
                            ItemKind::AssistantMessage
                        });
                        message.thread_id = open.thread.id.clone();
                        message.created_at = 64 + ix;
                        message.text = "Later message arrives while reading history.\n\n".repeat(6);
                        open.items.push(message);
                    }
                    open.transcript.changed(first);
                    cx.notify();
                });
                window.render_frame(app);
                resized
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert_eq!(list.logical_scroll_top(), resized,
                "passive marker/highlight motion and new responses must not follow the tail after the reader scrolls up");
            assert!(!list.is_following_tail());
            window.scroll(
                "transcript",
                ScrollDelta::Pixels(point(px(0.), px(-25.))),
                app,
            );
            window.render_frame(app);
            assert!(!list.is_following_tail(), "ordinary downward motion in history does not follow");
            // Keep scrolling as virtual rows ahead of us become measured.
            for _ in 0..12 {
                window.scroll(
                    "transcript",
                    ScrollDelta::Pixels(point(px(0.), px(-900.))),
                    app,
                );
                window.render_frame(app);
            }
        }).unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert!(
                list.is_following_tail(),
                "actively scrolling down to the end resumes following"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn cold_long_markdown_is_not_measured_until_parse_finishes(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{
            ListOffset, ScrollDelta, base::Root, point, size, test::TestWindowExt as _,
        };

        let data = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(project_dir.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Cold markdown fixture", Isolation::ProjectRoot)
            .unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }

        const LONG_ROW: usize = 8;
        for i in 0..84 {
            let mut message = item(ItemKind::AssistantMessage);
            message.thread_id = thread.id.clone();
            message.created_at = i as i64;
            message.text = if i == LONG_ROW || i == LONG_ROW + 3 {
                (0..140)
                    .map(|block| {
                        format!(
                            "## Block {block}\n\nA long wrapped reply. {}\n\n```text\nLong code sample.\n```\n\n",
                            "Content with varied width. ".repeat(1 + block % 5)
                        )
                    })
                    .collect()
            } else {
                "Ordinary assistant message.".repeat(1 + i % 3)
            };
            engine.store().insert_item(&message).unwrap();
        }

        cx.update(gpui_kit::init);
        let mut workspace = None;
        let handle = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            workspace = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let workspace = workspace.unwrap();
        let list = cx.update(|app| workspace.read(app).transcript_scroll.clone());
        let at = ListOffset {
            item_ix: LONG_ROW,
            offset_in_item: px(0.),
        };

        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert!(list.logical_scroll_top().item_ix > LONG_ROW + 20);
            list.scroll_to(at);
            window.render_frame(app);
            assert_eq!(list.logical_scroll_top(), at);
            assert!(
                list.bounds_for_item(LONG_ROW).is_none(),
                "the incomplete TextView must not publish its placeholder as a measured row"
            );
        })
        .unwrap();

        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert_eq!(
                list.logical_scroll_top(),
                at,
                "parsing must not move the anchor"
            );
            assert!(
                list.bounds_for_item(LONG_ROW).unwrap().size.height > px(2000.),
                "the measured row now includes the full mixed markdown reply"
            );
            window.scroll(
                "transcript",
                ScrollDelta::Pixels(point(px(0.), px(36.))),
                app,
            );
            window.render_frame(app);
            assert!(
                list.logical_scroll_top().item_ix < LONG_ROW,
                "an upward wheel event must still move into the preceding row"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn upward_wheel_enters_pending_tall_reply_from_its_end(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{
            ListOffset, ScrollDelta, base::Root, point, size, test::TestWindowExt as _,
        };

        let data = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(project_dir.path()).unwrap();
        let thread = engine
            .create_thread(
                &project.id,
                "Tall-row wheel fixture",
                Isolation::ProjectRoot,
            )
            .unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        const LONG: usize = 8;
        const LATE: usize = 23;
        const REFLOW: usize = 38;
        for i in 0..84 {
            let mut message = item(ItemKind::AssistantMessage);
            message.thread_id = thread.id.clone();
            message.created_at = i as i64;
            message.text = if i == LONG || i == LATE || i == REFLOW {
                (0..140)
                    .map(|b| format!("## Block {b}\n\nVaried mixed content paragraph. {}\n\n```text\nSynthetic sample\n```\n\n", "wrap ".repeat(6+b%11)))
                    .collect()
            } else {
                "Standard reply with a visible boundary.".repeat(1 + i % 5)
            };
            engine.store().insert_item(&message).unwrap();
        }

        cx.update(gpui_kit::init);
        let mut workspace = None;
        let handle = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            workspace = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let workspace = workspace.unwrap();
        let list = cx.update(|app| workspace.read(app).transcript_scroll.clone());
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            list.scroll_to(ListOffset {
                item_ix: LONG + 1,
                offset_in_item: px(0.),
            });
            window.render_frame(app);
            assert!(
                workspace
                    .read(app)
                    .open
                    .as_ref()
                    .unwrap()
                    .transcript
                    .pending_markdown
                    .borrow()
                    .contains_key(&LONG),
                "fixture must put a cold parsing row immediately above the viewport"
            );
            for delta in [18., 13., 7.] {
                window.scroll(
                    "transcript",
                    ScrollDelta::Pixels(point(px(0.), px(delta))),
                    app,
                );
            }
            window.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            window.simulate_next_frame(app);
            window.render_frame(app);
            let anchor = list.logical_scroll_top();
            assert_eq!(anchor.item_ix, LONG);
            let height = list.bounds_for_item(LONG).unwrap().size.height;
            assert!(height > px(2000.));
            assert_eq!(
                height - anchor.offset_in_item,
                px(38.),
                "small upward wheel events must enter the tall row from its end and retain their combined distance"
            );
        }).unwrap();

        // Changing the viewport width invalidates the list's measurements.
        // A subsequent reversal must cancel, not replay, deferred momentum.
        cx.update_window(handle.into(), |_, window, app| {
            let after_cold = ListOffset {
                item_ix: REFLOW + 1,
                offset_in_item: px(0.),
            };
            list.scroll_to(after_cold);
            window.render_frame(app);
            let width = list.viewport_bounds().size.width;
            workspace.update(app, |view, cx| {
                view.sidebar_open = false;
                cx.notify();
            });
            window.render_frame(app);
            assert!(
                list.viewport_bounds().size.width > width,
                "fixture reflows the transcript"
            );
            window.scroll(
                "transcript",
                ScrollDelta::Pixels(point(px(0.), px(18.))),
                app,
            );
            assert!(workspace.read(app).deferred_upward_wheel.is_some());
            window.scroll(
                "transcript",
                ScrollDelta::Pixels(point(px(0.), px(-12.))),
                app,
            );
            assert!(workspace.read(app).deferred_upward_wheel.is_none());
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            window.simulate_next_frame(app);
            window.render_frame(app);
            assert_eq!(
                list.logical_scroll_top(),
                ListOffset {
                    item_ix: REFLOW + 1,
                    offset_in_item: px(12.)
                },
                "the new downward input wins over the deferred upward motion even after reflow"
            );
        })
        .unwrap();

        // A long-suspended frame must not replay a wheel gesture even if the
        // parse has now succeeded and the preceding row has a real height.
        let after_late = ListOffset {
            item_ix: LATE + 1,
            offset_in_item: px(0.),
        };
        let text = cx
            .update_window(handle.into(), |_, window, app| {
                list.scroll_to(after_late);
                window.render_frame(app);
                window.scroll(
                    "transcript",
                    ScrollDelta::Pixels(point(px(0.), px(18.))),
                    app,
                );
                let ws = workspace.read(app);
                assert!(ws.deferred_upward_wheel.is_some());
                let open = ws.open.as_ref().unwrap();
                open.transcript
                    .wheel_markdown(&open.items[LATE].id)
                    .unwrap()
            })
            .unwrap();
        cx.background_executor
            .advance_clock(Duration::from_millis(800));
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            assert!(!text.read(app).is_parsing());
            window.render_frame(app);
            window.simulate_next_frame(app);
            window.render_frame(app);
            assert_eq!(
                list.logical_scroll_top(),
                after_late,
                "do not replay stale input"
            );
        })
        .unwrap();
    }

    #[test]
    fn long_folded_trace_costs_one_row_and_marker_jumps_stay_exact() {
        let mut items = vec![item(ItemKind::UserMessage)];
        items.extend((0..10_000).map(|_| item(ItemKind::ToolCall)));
        items.push(item(ItemKind::UserMessage));
        let rows = Rows::new(
            &items,
            false,
            &HashSet::new(),
            ToolCallVisibility::ShowAll,
            None,
        );
        assert_eq!(rows.entries.len(), 3);
        assert_eq!(rows.markers, [0, 10_001]);
        assert_eq!(rows.row_for(9_999), 1);
        assert_eq!(rows.row_for(rows.markers[1]), 2);
        assert_eq!(rows.entries[2].item(), 10_001);
    }

    #[test]
    fn completed_expanded_live_and_running_tail_traces_keep_their_steps() {
        let mut items: Vec<_> = (0..3).map(|_| item(ItemKind::Reasoning)).collect();
        let expanded = HashSet::from([items[0].id.clone()]);
        let rows = Rows::new(&items, false, &expanded, ToolCallVisibility::ShowAll, None);
        assert_eq!(
            rows.entries,
            [
                Row::Header {
                    start: 0,
                    end: 3,
                    folded: false
                },
                Row::Indented(1),
                Row::Indented(2)
            ]
        );
        let live = [Row::Item(0), Row::Item(1), Row::Item(2)];
        assert_eq!(
            Rows::new(
                &items,
                true,
                &HashSet::new(),
                ToolCallVisibility::ShowAll,
                None
            )
            .entries,
            live
        );
        items[1].status = ItemStatus::InProgress;
        items.push(item(ItemKind::AssistantMessage));
        assert_eq!(
            &Rows::new(
                &items,
                false,
                &HashSet::new(),
                ToolCallVisibility::ShowAll,
                None
            )
            .entries[..3],
            &live
        );
    }

    #[test]
    fn a_finished_turn_folds_to_its_last_reply_and_a_running_one_stays_open() {
        let mut items = vec![
            item(ItemKind::UserMessage),
            item(ItemKind::AssistantMessage),
            item(ItemKind::Error),
            item(ItemKind::CommandExecution),
            item(ItemKind::AssistantMessage),
            item(ItemKind::UserMessage),
            item(ItemKind::CommandExecution),
            item(ItemKind::AssistantMessage),
        ];
        let first = [
            Row::Item(0),
            Row::Fold {
                start: 1,
                end: 4,
                folded: true,
            },
            Row::Item(2),
            Row::Item(4),
            Row::Item(5),
        ];
        let running = Rows::new(
            &items,
            true,
            &HashSet::new(),
            ToolCallVisibility::ShowAll,
            None,
        );
        assert_eq!(running.entries[..5], first);
        assert_eq!(
            running.entries[5..],
            [Row::Working { prompt: 5 }, Row::Item(6), Row::Item(7)]
        );
        // An error stays in sight; the steps around it lead to the fold.
        assert_eq!([1, 2, 3, 4].map(|i| running.row_for(i)), [1, 2, 1, 3]);
        assert_eq!(running.folded_under(3), Some(4));
        assert_eq!(running.folded_under(2), None);

        let opened = Rows::new(
            &items,
            false,
            &HashSet::from([items[4].id.clone()]),
            ToolCallVisibility::ShowAll,
            None,
        );
        assert_eq!(opened.row_for(3), 4);
        assert_eq!(opened.folded_under(3), None);
        assert_eq!(opened.folded_under(6), Some(7));

        // A picture after the answer doesn't take the answer's place.
        let mut pictured = items.clone();
        pictured[7].text = "Done.".into();
        pictured.push(item(ItemKind::AssistantMessage));
        let with_picture = Rows::new(
            &pictured,
            false,
            &HashSet::new(),
            ToolCallVisibility::ShowAll,
            None,
        );
        assert_eq!(with_picture.folded_under(6), Some(7));
        assert_eq!(with_picture.folded_under(8), None);

        // After a stop the reader sees how far the turn got.
        items.push(item(ItemKind::RunInterruptResult));
        let stopped = Rows::new(
            &items,
            false,
            &HashSet::new(),
            ToolCallVisibility::ShowAll,
            None,
        );
        assert_eq!(stopped.folded_under(6), None);
    }

    #[gpui_kit::test]
    fn hidden_calls_keep_the_reader_in_place_and_find_brings_them_back(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let engine = Engine::in_memory(dirs[0].path()).unwrap();
        let project = engine.add_project(dirs[1].path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Busy", Isolation::ProjectRoot)
            .unwrap();
        cache_agents_for_test(&engine);
        for turn in 0..20 {
            for (at, (kind, text)) in [
                (ItemKind::UserMessage, "Do it"),
                (ItemKind::AssistantMessage, "Looking."),
                (ItemKind::CommandExecution, "ls"),
                (ItemKind::AssistantMessage, "Done."),
            ]
            .into_iter()
            .enumerate()
            {
                let mut entry = item(kind);
                entry.thread_id = thread.id.clone();
                entry.created_at = (turn * 4 + at) as i64;
                entry.text = text.to_owned();
                engine.store().insert_item(&entry).unwrap();
            }
        }
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let handle = cx.open_window(gpui_kit::size(px(1100.), px(640.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, dirs[0].path().into(), window, cx));
            workspace = Some(entity.clone());
            gpui_kit::base::Root::new(entity, window, cx)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            let rows = |app: &App| {
                let ws = workspace.read(app);
                let open = ws.open.as_ref().unwrap();
                open.transcript.sync(open, &ws.transcript_scroll)
            };
            // The reader is at the prompt of the sixth turn.
            let list = workspace.read(app).transcript_scroll.clone();
            list.set_follow_mode(gpui_kit::FollowMode::Normal);
            let top = rows(app).row_for(20);
            list.scroll_to(gpui_kit::ListOffset {
                item_ix: top,
                offset_in_item: px(0.),
            });
            window.render_frame(app);
            let shown = |app: &App| {
                let rows = rows(app);
                rows.entries[list.logical_scroll_top().item_ix].item()
            };
            assert_eq!(shown(app), 20);
            let all = rows(app).entries.len();

            workspace.update(app, |ws, cx| {
                ws.settings.tool_calls = ToolCallVisibility::Zen;
                cx.notify();
            });
            window.render_frame(app);
            // Prompt and answer only: no fold, no command, no words on the way.
            assert_eq!(rows(app).entries.len(), 40);
            assert_eq!(shown(app), 20);

            workspace.update(app, |ws, cx| ws.open_thread_find(window, cx));
            window.render_frame(app);
            assert_eq!(rows(app).entries.len(), all);
            assert_eq!(shown(app), 20);
            workspace.update(app, |ws, cx| ws.close_thread_find(window, cx));
            window.render_frame(app);
            assert_eq!(rows(app).entries.len(), 40);
            assert_eq!(shown(app), 20);

            // A jump to a message the mode leaves out shows it.
            let source = {
                let open = workspace.read(app).open.as_ref().unwrap();
                perihelion_core::ReplyContext::from_source(&open.items[21]).unwrap()
            };
            assert!(!rows(app).shows(21));
            workspace.update(app, |ws, cx| {
                let target = crate::workspace::scroll::Destination::Message {
                    thread: thread.id.clone(),
                    source,
                };
                ws.smooth_scroll_to(target, window, cx);
            });
            window.render_frame(app);
            assert!(rows(app).shows(21));
            assert_eq!(rows(app).entries[rows(app).row_for(21)].item(), 21);

            // A hidden call that is running leaves "Thinking" in its place.
            list.set_follow_mode(gpui_kit::FollowMode::Tail);
            for (mode, thinking) in [
                (ToolCallVisibility::HideSuccessful, false),
                (ToolCallVisibility::HideAll, true),
            ] {
                workspace.update(app, |ws, cx| {
                    ws.settings.tool_calls = mode;
                    let open = ws.open.as_mut().unwrap();
                    open.running = Some("agent".into());
                    let mut call = item(ItemKind::CommandExecution);
                    call.status = ItemStatus::InProgress;
                    open.items.push(call);
                    open.transcript.changed(open.items.len() - 1);
                    cx.notify();
                });
                window.render_frame(app);
                assert_eq!(
                    window.try_find("transcript-pending-status").is_some(),
                    thinking,
                    "{mode:?}"
                );
            }
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_chat_can_open_at_the_last_prompt_instead_of_its_end(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let engine = Engine::in_memory(dirs[0].path()).unwrap();
        let project = engine.add_project(dirs[1].path()).unwrap();
        cache_agents_for_test(&engine);
        engine
            .update_settings(|settings| settings.open_threads_at_last_message = true)
            .unwrap();
        // A long reply under the last prompt, in a chat never laid out before.
        let chats: Vec<ThreadId> = ["One", "Two"]
            .iter()
            .map(|title| {
                let thread = engine
                    .create_thread(&project.id, title, Isolation::ProjectRoot)
                    .unwrap();
                for at in 0..60 {
                    let mut entry = item(if at % 2 == 0 {
                        ItemKind::UserMessage
                    } else {
                        ItemKind::AssistantMessage
                    });
                    entry.thread_id = thread.id.clone();
                    entry.created_at = at;
                    entry.text = if at == 59 {
                        "A long line of the answer.\n\n".repeat(80)
                    } else {
                        format!("Message {at}")
                    };
                    engine.store().insert_item(&entry).unwrap();
                }
                thread.id
            })
            .collect();
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let handle = cx.open_window(gpui_kit::size(px(1100.), px(640.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, dirs[0].path().into(), window, cx));
            workspace = Some(entity.clone());
            gpui_kit::base::Root::new(entity, window, cx)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            for chat in &chats {
                workspace.update(app, |ws, cx| ws.open_thread(chat, window, cx));
                window.render_frame(app);
                let ws = workspace.read(app);
                let open = ws.open.as_ref().unwrap();
                let rows = open.transcript.sync(open, &ws.transcript_scroll);
                let top = ws.transcript_scroll.logical_scroll_top();
                assert_eq!(rows.entries[top.item_ix].item(), 58);
                assert!(!ws.transcript_scroll.is_following_tail());
            }
            // Where the reader left a chat still wins.
            let list = workspace.read(app).transcript_scroll.clone();
            list.scroll_to(gpui_kit::ListOffset {
                item_ix: 4,
                offset_in_item: px(0.),
            });
            window.render_frame(app);
            for chat in [&chats[0], &chats[1]] {
                workspace.update(app, |ws, cx| ws.open_thread(chat, window, cx));
                window.render_frame(app);
            }
            assert_eq!(list.logical_scroll_top().item_ix, 4);
        })
        .unwrap();
    }
}
