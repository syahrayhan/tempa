//! Local, temporary Find within the open conversation. Never sends a prompt,
//! queries another thread, or stores the user's query in project data.
use super::*;
use perihelion_core::ReplyContext;
use perihelion_engine::ToolCallVisibility;
use std::cell::RefCell;

pub(super) fn init(cx: &mut App) {
    // The key that opens it is `chat.find` in the shortcut list.
    cx.bind_keys(["enter", "shift-enter", "escape"].into_iter().map(|key| {
        KeyBinding::new(
            key,
            gpui_kit::NoAction,
            Some("PerihelionThreadFind > Input"),
        )
    }));
}

#[derive(Default)]
struct Index {
    indexed: bool,
    hits: Vec<usize>,
}

pub(super) struct Finder {
    thread: ThreadId,
    query: String,
    selected: Option<ItemId>,
    index: RefCell<Index>,
}

impl Finder {
    fn new(thread: ThreadId) -> Self {
        Self {
            thread,
            query: String::new(),
            selected: None,
            index: RefCell::default(),
        }
    }

    pub(super) fn set_query(&mut self, text: &str) {
        let query = text.trim().to_lowercase();
        if self.query != query {
            self.query = query;
            self.selected = None;
            self.index.get_mut().indexed = false;
        }
    }

    fn refresh(&self, open: &OpenThread) {
        let dirty = open.transcript.take_find_dirty_from();
        let mut cached = self.index.borrow_mut();
        let start = match (cached.indexed, dirty) {
            (false, _) => 0,
            (true, None) => return,
            (true, Some(start)) => start.min(open.items.len()),
        };
        let keep = cached.hits.partition_point(|&ix| ix < start);
        cached.hits.truncate(keep);
        if !self.query.is_empty() {
            cached.hits.extend(
                open.items[start..]
                    .iter()
                    .enumerate()
                    .filter_map(|(ix, item)| {
                        if item.thread_id != self.thread {
                            return None;
                        }
                        let body = ReplyContext::visible_body(item)?;
                        body.to_lowercase()
                            .contains(&self.query)
                            .then_some(start + ix)
                    }),
            );
        }
        cached.indexed = true;
    }

    fn position(&self, open: &OpenThread, hits: &[usize]) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        hits.iter().position(|&ix| open.items[ix].id == *selected)
    }
}

impl Workspace {
    pub(super) fn open_thread_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::Settings
            && let Some((view, _)) = &self.settings_view
        {
            view.update(cx, |view, cx| view.focus_search(window, cx));
            return;
        }
        if let Some(page) = self.shown_page().cloned() {
            if self.palette.is_none() && !self.right_panel_maximized() {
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
            find.selected = Some(source.source_id.clone());
            let thread = open.thread.id.clone();
            self.smooth_scroll_to(scroll::Destination::Message { thread, source }, window, cx);
        }
    }

    pub(super) fn close_thread_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.thread_find = None;
        self.apply_tool_calls();
        self.find_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.composer
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn step_thread_find(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((find, open)) = self.thread_find.as_mut().zip(self.open.as_ref()) else {
            return;
        };
        if find.thread != open.thread.id || self.panel != Panel::Chat {
            return;
        }
        find.refresh(open);
        let hit = {
            let cache = find.index.borrow();
            let n = cache.hits.len();
            if n == 0 {
                return;
            }
            let ix = match (find.position(open, &cache.hits), backwards) {
                (None, false) => 0,
                (None, true) => n - 1,
                (Some(0), true) => n - 1,
                (Some(i), true) => i - 1,
                (Some(i), false) => (i + 1) % n,
            };
            cache.hits[ix]
        };
        let Some(source) = ReplyContext::from_source(&open.items[hit]) else {
            return;
        };
        find.selected = Some(source.source_id.clone());
        self.smooth_scroll_to(
            scroll::Destination::Message {
                thread: open.thread.id.clone(),
                source,
            },
            window,
            cx,
        );
        cx.notify();
    }

    pub(super) fn is_find_selection(&self, thread: &ThreadId, id: &ItemId) -> bool {
        self.thread_find
            .as_ref()
            .is_some_and(|f| &f.thread == thread && f.selected.as_ref() == Some(id))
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
        find.refresh(open);
        let cache = find.index.borrow();
        let n = cache.hits.len();
        let label = if find.query.is_empty() {
            String::new()
        } else if let Some(i) = find.position(open, &cache.hits) {
            format!("{} / {n}", i + 1)
        } else if n == 1 {
            "1 match".to_owned()
        } else {
            format!("{n} matches")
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
        Some(
            h_flex()
                .id("thread-find-bar")
                .key_context("PerihelionThreadFind")
                .w_full()
                .min_w_0()
                .flex_none()
                .gap_1()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .capture_key_down(cx.listener(
                    |this, event: &gpui_kit::KeyDownEvent, window, cx| {
                        // Do not consume activation keys from a focused button or an IME.
                        let mods = event.keystroke.modifiers;
                        if !this.find_input.focus_handle(cx).is_focused(window)
                            || this.find_input.read(cx).is_composing()
                            || mods.control
                            || mods.platform
                            || mods.alt
                            || mods.function
                        {
                            return;
                        }
                        match event.keystroke.key.as_str() {
                            "enter" => this.step_thread_find(mods.shift, window, cx),
                            "escape" => this.close_thread_find(window, cx),
                            _ => return,
                        }
                        cx.stop_propagation();
                    },
                ))
                .child(
                    div().min_w_0().flex_1().child(
                        Input::new(&self.find_input)
                            .small()
                            .id("thread-find-input")
                            .accessibility_id("thread-find-input")
                            .aria_label("Search messages in this thread"),
                    ),
                )
                .child(
                    div()
                        .text_xs()
                        .flex_none()
                        .text_color(cx.theme().muted_foreground)
                        .child(label),
                )
                .child(step(
                    true,
                    "thread-find-prev",
                    IconName::ChevronUp,
                    "Previous matching message",
                ))
                .child(step(
                    false,
                    "thread-find-next",
                    IconName::ChevronDown,
                    "Next matching message",
                ))
                .child(
                    Button::new("thread-find-close")
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .accessibility_label("Close find")
                        .tooltip("Close find")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.close_thread_find(window, cx)),
                        ),
                )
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
            assert_eq!(view.read(app).thread_find.as_ref().unwrap().query, "néedle");
            assert_eq!(
                view.read(app)
                    .thread_find
                    .as_ref()
                    .unwrap()
                    .index
                    .borrow()
                    .hits,
                [2, 233]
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
                [2, 233, 236]
            );
            assert_eq!(list.logical_scroll_top().item_ix, 2);
            w.click("thread-find-next", app);
            w.render_frame(app);
            assert!(view.read(app).is_find_selection(&a.id, &expected[1]));
            w.click("thread-find-input", app);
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
}
