//! Moving text between a reply and its side chat, and forking from a reply.

use super::*;
use gpui_kit::base::ElementExt as _;

/// Longest passage T3 quotes into a side chat.
const MAX_QUOTE_CHARS: usize = 8_000;

/// `text` as a Markdown block quote.
pub(super) fn block_quote(text: &str) -> String {
    text.trim()
        .lines()
        .map(|line| format!("> {line}").trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

impl Workspace {
    /// The action for text selected in a reply; nothing without a selection.
    pub(super) fn ask_in_side_chat_action(
        &self,
        item: &Item,
        selected: String,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if selected.trim().is_empty() {
            return None;
        }
        let too_long = selected.chars().count() > MAX_QUOTE_CHARS;
        let thread = item.thread_id.clone();
        let source = item.id.clone();
        let read = self.read_from_here_button(item, &selected, cx);
        Some(
            div()
                .flex()
                .gap_1()
                .child(self.cite_button(item, &selected, cx))
                // Pressing the button must not drop the selection it quotes.
                .keep_text_selection("keep-reply-selection")
                .child(
                    Button::new(SharedString::from(format!("ask-side-chat-{}", item.id)))
                        .outline()
                        .xsmall()
                        .icon(IconName::MessagesSquare)
                        .label("Ask in side chat")
                        .accessibility_label("Ask in side chat")
                        .disabled(too_long)
                        .when(too_long, |this| {
                            this.tooltip("The selection is too long to quote")
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if !this.side_chats.contains_key(&thread) {
                                this.side_sources.insert(thread.clone(), source.clone());
                            }
                            this.ask_in_side_chat(&thread, &selected, window, cx);
                        })),
                )
                .children(read)
                .into_any_element(),
        )
    }

    /// Opens the side chat with `selected` quoted above its input. Nothing is
    /// sent until the user asks.
    pub(super) fn ask_in_side_chat(
        &mut self,
        thread: &ThreadId,
        selected: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .open
            .as_ref()
            .is_none_or(|open| &open.thread.id != thread)
        {
            return;
        }
        self.side_quotes
            .insert(thread.clone(), selected.trim().to_owned());
        self.open_surface(Surface::SideChat, window, cx);
        self.side_chat_input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// The quoted passage waiting above the side chat's input.
    pub(super) fn render_side_quote(
        &self,
        thread: &ThreadId,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let quote = self.side_quotes.get(thread)?;
        let thread = thread.clone();
        Some(
            h_flex()
                .id("side-chat-quote")
                .flex_none()
                .w_full()
                .min_w_0()
                .px_3()
                .py_1()
                .gap_1()
                .border_t_1()
                .border_color(cx.theme().border)
                .bg(theme::palette(cx).inset)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(quote.split_whitespace().collect::<Vec<_>>().join(" ")),
                )
                .child(
                    Button::new("remove-side-chat-quote")
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .accessibility_label("Remove quote")
                        .tooltip("Remove quote")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.side_quotes.remove(&thread);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// Puts a side chat answer into the main composer as a quote, after what
    /// is already there.
    pub(super) fn add_side_answer_to_chat(
        &mut self,
        answer: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let quote = format!("{}\n", block_quote(answer));
        self.append_to_composer(&quote, window, cx);
    }

    /// "Fork from this response" under a finished reply.
    pub(super) fn fork_from_action(&self, item: &Item, cx: &Context<Self>) -> Button {
        let id = item.id.clone();
        let thread = item.thread_id.clone();
        Button::new(SharedString::from(format!("fork-from-{}", item.id)))
            .ghost()
            .xsmall()
            .icon(IconName::GitFork)
            .accessibility_label("Fork from this response")
            .tooltip("Fork from this response")
            .on_click(cx.listener(move |this, _, window, cx| {
                if this
                    .open
                    .as_ref()
                    .is_some_and(|open| open.thread.id == thread)
                {
                    this.fork_at(Some(&id), window, cx);
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, test::TestWindowExt as _};

    #[test]
    fn a_quote_marks_every_line() {
        assert_eq!(block_quote(" one\n\ntwo \n"), "> one\n>\n> two");
    }

    #[gpui_kit::test]
    fn quotes_move_between_a_reply_and_its_side_chat(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(work.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Parent", Isolation::ProjectRoot)
            .unwrap();
        cache_agents_for_test(&engine);
        let reply = |text: &str, time| Item {
            id: ItemId::generate(),
            thread_id: thread.id.clone(),
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            kind: ItemKind::AssistantMessage,
            text: text.into(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: time,
        };
        let first = reply("First answer", 1);
        engine.store().insert_item(&first).unwrap();
        engine
            .store()
            .insert_item(&reply("Second answer", 2))
            .unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(1300.), px(900.)), |w, app| {
            let ws = app.new(|ctx| Workspace::new(engine.clone(), data.path().into(), w, ctx));
            view = Some(ws.clone());
            Root::new(ws, w, app)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, app| {
            view.update(app, |ws, ctx| ws.open_thread(&thread.id, w, ctx));
            w.render_frame(app);
            w.render_frame(app);
            let ask = SharedString::from(format!("ask-side-chat-{}", first.id));
            assert!(w.try_find(ask.clone()).is_none());
            // Drag over the reply's line, just above its actions.
            let actions = w
                .find(SharedString::from(format!("fork-from-{}", first.id)))
                .bounds();
            let line = actions.top() - px(14.);
            w.drag(
                gpui_kit::point(actions.left() - px(46.), line),
                gpui_kit::point(actions.left() + px(300.), line),
                app,
            );
            w.render_frame(app);
            w.click(ask, app);
            assert_eq!(view.read(app).side_quotes[&thread.id], "First answer");
            view.update(app, |ws, ctx| {
                ws.close_side_chat(w, ctx);
                ws.composer
                    .update(ctx, |editor, cx| editor.set_value("My draft", w, cx));
                ws.ask_in_side_chat(&thread.id, " a passage ", w, ctx);
                assert_eq!(ws.surface(), Some(Surface::SideChat));
                assert_eq!(ws.side_quotes[&thread.id], "a passage");
                // Quoting sends nothing and leaves the parent's draft alone.
                assert!(ws.side_chats.is_empty());
                assert_eq!(ws.composer.read(ctx).value(), "My draft");

                ws.add_side_answer_to_chat("Line one\nLine two", w, ctx);
                assert_eq!(
                    ws.composer.read(ctx).value(),
                    "My draft\n\n> Line one\n> Line two\n"
                );
            });
            w.render_frame(app);
            w.click("remove-side-chat-quote", app);
            assert!(view.read(app).side_quotes.is_empty());

            w.render_frame(app);
            w.click(SharedString::from(format!("fork-from-{}", first.id)), app);
            let fork = view.read(app).open.as_ref().unwrap().thread.clone();
            assert_eq!(fork.parent_thread_id.as_ref(), Some(&thread.id));
            let texts: Vec<_> = engine
                .store()
                .list_items(&fork.id)
                .unwrap()
                .into_iter()
                .map(|item| item.text)
                .collect();
            assert_eq!(texts, ["First answer"]);
        })
        .unwrap();
    }
}
