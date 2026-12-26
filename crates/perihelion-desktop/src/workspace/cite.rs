//! Cite: text selected in a reply becomes a chip of the message, with an optional
//! comment. The message carries it as T3 writes it: `[assistant-quote-<id>]` where
//! the cursor was, and one `<assistant_citations>` block the agent reads. T3 numbers
//! the quotes when it sends, since its composer holds them whole; here the marker is
//! plain text that outlives the run, so an id is unique from the start.
// ponytail: a plan is citable as the reply it arrives as; the step list of a
// structured plan is not selectable text.

use super::references::ChatReference;
use super::*;
use gpui_kit::base::{TestSupportExt as _, TextSelection};
use perihelion_core::{
    CITATIONS_CLOSE as CLOSE, CITATIONS_COMMENTED as COMMENTED, CITATIONS_OPEN as OPEN,
    CITATIONS_PLAIN as PLAIN, CitationEntry as Entry, CitationWire as Wire, ReplyContext,
    plain_citations, split_citation_block,
};

/// Longest passage, and longest comment, T3 takes.
pub(super) const MAX_CITE_CHARS: usize = 8_000;
const LABEL_CHARS: usize = 64;
const PREFIX: &str = "assistant-quote-";
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Citation {
    pub(super) id: String,
    pub(super) message: ItemId,
    pub(super) text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) comment: String,
}

/// What a chip says: the comment, else the quoted text, on one short line.
pub(super) fn label(citation: &Citation) -> String {
    let words = if citation.comment.trim().is_empty() {
        &citation.text
    } else {
        &citation.comment
    };
    let line = words.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(LABEL_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

fn marker(citation: &Citation) -> String {
    format!("[{}]", citation.id)
}

/// `text` without the markers of the cites among `references`.
pub(super) fn without_markers(text: &str, references: &[ChatReference]) -> String {
    let mut text = text.to_owned();
    for citation in references.iter().filter_map(|r| r.quote.as_ref()) {
        let marker = marker(citation);
        text = text.replace(&format!("{marker} "), "").replace(&marker, "");
    }
    text
}

/// `text` with each quote among `references` written where its marker is, for
/// a row or a box that shows no chips.
pub(super) fn written_out(text: &str, references: &[ChatReference]) -> String {
    plain_citations(&with_citations(text.to_owned(), references)).into_owned()
}

/// Adds the block of the cites among `references` to `prompt`.
pub(super) fn with_citations(mut prompt: String, references: &[ChatReference]) -> String {
    let entries: Vec<Entry> = references
        .iter()
        .filter_map(|reference| {
            let citation = reference.quote.as_ref()?;
            // The block says each id is in the text above.
            prompt.contains(&marker(citation)).then(|| Entry {
                id: citation.id.clone(),
                citation: Wire {
                    version: 1,
                    thread_id: reference.source.clone(),
                    message_id: citation.message.clone(),
                    text: citation.text.clone(),
                    comment: citation.comment.clone(),
                },
            })
        })
        .collect();
    if entries.is_empty() {
        return prompt;
    }
    let description = if entries.iter().any(|e| !e.citation.comment.is_empty()) {
        COMMENTED
    } else {
        PLAIN
    };
    let Ok(data) = serde_json::to_string_pretty(&entries) else {
        return prompt;
    };
    // Quoted text can then never hold the block's own tags.
    let data = data
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");
    prompt.push_str(&format!("\n\n{OPEN}{description}\n{data}{CLOSE}"));
    prompt
}

/// A prompt without the block `with_citations` added, and its cites. A block that
/// does not read back exactly stays text.
pub(super) fn split_citations(prompt: &str) -> (&str, Vec<ChatReference>) {
    let Some((body, entries, "")) = split_citation_block(prompt) else {
        return (prompt, Vec::new());
    };
    let references = entries
        .into_iter()
        .map(|entry| {
            ChatReference::cite(
                entry.citation.thread_id,
                Citation {
                    id: entry.id,
                    message: entry.citation.message_id,
                    text: entry.citation.text,
                    comment: entry.citation.comment,
                },
            )
        })
        .collect();
    (body.trim_end(), references)
}

/// The comment being typed for one cite chip.
pub(super) struct CiteComment {
    id: String,
    input: Entity<InputState>,
    _subscription: Subscription,
}

impl Workspace {
    /// "Cite" for text selected in a reply.
    pub(super) fn cite_button(&self, item: &Item, selected: &str, cx: &Context<Self>) -> Button {
        // The shortcut cites what was last drawn as selected.
        *self.citable.borrow_mut() = Some((item.id.clone(), selected.to_owned()));
        let too_long = selected.chars().count() > MAX_CITE_CHARS;
        let item = item.id.clone();
        let selected = selected.to_owned();
        Button::new(SharedString::from(format!("cite-{item}")))
            .outline()
            .xsmall()
            .icon(IconName::MessageSquareQuote)
            .label("Cite")
            .accessibility_label("Cite")
            .disabled(too_long)
            .when(too_long, |this| {
                this.tooltip("The selection is too long to quote")
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.cite(&item, &selected, window, cx);
            }))
    }

    /// The `chat.citeSelection` shortcut.
    pub(super) fn cite_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = TextSelection::selected_text(window, cx);
        let item = (self.citable.borrow().as_ref())
            // Stale once the selection moved on.
            .filter(|(_, text)| *text == selected)
            .map(|(item, _)| item.clone());
        if let Some(item) = item {
            self.cite(&item, &selected, window, cx);
        }
    }

    /// Attaches `selected` of the reply `item` and marks its place in the text.
    pub(super) fn cite(
        &mut self,
        item: &ItemId,
        selected: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = selected.trim();
        let Some(open) = &self.open else { return };
        if text.is_empty()
            || text.chars().count() > MAX_CITE_CHARS
            || !open.items.iter().any(|other| other.id == *item)
        {
            return;
        }
        // The end of a v7 id is its random part.
        let random = ItemId::generate().to_string();
        let reference = ChatReference::cite(
            open.thread.id.clone(),
            Citation {
                id: format!("{PREFIX}{}", &random[random.len() - 8..]),
                message: item.clone(),
                text: text.to_owned(),
                comment: String::new(),
            },
        );
        let mark = reference.quote.as_ref().map(marker).unwrap_or_default();
        if !self.attach_pointer(reference.clone(), cx) {
            return;
        }
        self.cites_made.push(reference);
        TextSelection::clear(window, cx);
        *self.citable.borrow_mut() = None;
        self.composer.update(cx, |state, cx| {
            state.replace(format!("{mark} "), window, cx);
            state.focus(window, cx);
        });
    }

    /// The chips follow the markers, as T3's follow its inline links: a marker deleted
    /// by hand takes its quote along, one pasted or undone back brings it again.
    pub(super) fn sync_cites(&mut self, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().to_string();
        let marked = |r: &ChatReference| {
            (r.quote.as_ref()).is_none_or(|citation| text.contains(&marker(citation)))
        };
        let (kept, dropped): (Vec<_>, Vec<_>) = std::mem::take(&mut self.attached_references)
            .into_iter()
            .partition(marked);
        self.attached_references = kept;
        // A draft brought its quotes along, so this may be the only copy.
        for reference in dropped {
            self.cites_made.retain(|r| !r.same(&reference));
            self.cites_made.push(reference);
        }
        let back: Vec<_> = (self.cites_made.iter())
            .filter(|r| marked(r) && !self.attached_references.iter().any(|a| a.same(r)))
            .cloned()
            .collect();
        for reference in back {
            self.attach_pointer(reference, cx);
        }
    }

    /// Takes the chips of the quotes marked in `text` off the composer: text that
    /// goes to another chat goes with them, through here and `write_with_cites`.
    pub(super) fn take_cites(&mut self, text: &str) -> Vec<ChatReference> {
        let (taken, kept) = std::mem::take(&mut self.attached_references)
            .into_iter()
            .partition(|r| (r.quote.as_ref()).is_some_and(|c| text.contains(&marker(c))));
        self.attached_references = kept;
        taken
    }

    /// Writes `text` into the composer with the chips `take_cites` took for it.
    pub(super) fn write_with_cites(
        &mut self,
        text: String,
        cites: Vec<ChatReference>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attached_references.extend(cites);
        self.write_draft_text(text, window, cx);
    }

    /// Takes the marker of a removed cite out of the composer.
    pub(super) fn forget_cite(
        &mut self,
        reference: &ChatReference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(citation) = &reference.quote else {
            return;
        };
        if self
            .cite_comment
            .as_ref()
            .is_some_and(|edit| edit.id == citation.id)
        {
            self.cite_comment = None;
        }
        let text = self.composer.read(cx).value().to_string();
        let kept = without_markers(&text, std::slice::from_ref(reference));
        if kept != text {
            self.write_draft_text(kept, window, cx);
        }
    }

    /// Shows the cited words where they were said.
    pub(super) fn show_citation(
        &mut self,
        thread: &ThreadId,
        message: &ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open.as_ref().is_none_or(|o| o.thread.id != *thread) {
            self.open_thread(thread, window, cx);
        }
        let source = self
            .open
            .as_ref()
            .filter(|open| open.thread.id == *thread)
            .and_then(|open| open.items.iter().find(|item| item.id == *message))
            .and_then(ReplyContext::from_source);
        match source {
            Some(source) => {
                let target = scroll::Destination::Message {
                    thread: thread.clone(),
                    source,
                };
                self.smooth_scroll_to(target, window, cx);
            }
            None => {
                self.notice = Some("The quoted message is no longer available.".into());
            }
        }
        cx.notify();
    }

    /// Opens or closes the comment box of the cite `id`.
    pub(super) fn toggle_cite_comment(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cite_comment.take().is_some_and(|edit| edit.id == id) {
            cx.notify();
            return;
        }
        let Some(comment) = (self.attached_references.iter())
            .filter_map(|r| r.quote.as_ref())
            .find(|c| c.id == id)
            .map(|c| c.comment.clone())
        else {
            return;
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Comment on this quote"));
        input.update(cx, |input, cx| {
            input.set_value(comment, window, cx);
            input.focus(window, cx);
        });
        let cite = id.to_owned();
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this, input, event, window, cx| match event {
                InputEvent::Change => {
                    let value: String = (input.read(cx).value().chars())
                        .take(MAX_CITE_CHARS)
                        .collect();
                    this.comment_cite(&cite, value, cx);
                }
                InputEvent::PressEnter { .. } => {
                    this.cite_comment = None;
                    this.composer
                        .update(cx, |state, cx| state.focus(window, cx));
                    cx.notify();
                }
                _ => {}
            },
        );
        self.cite_comment = Some(CiteComment {
            id: id.to_owned(),
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn comment_cite(&mut self, id: &str, comment: String, cx: &mut Context<Self>) {
        for reference in self
            .attached_references
            .iter_mut()
            .chain(&mut self.cites_made)
        {
            reference.set_comment(id, &comment);
        }
        self.schedule_composer_draft_save(cx);
        cx.notify();
    }

    pub(super) fn render_cite_comment(&self) -> Option<AnyElement> {
        let edit = self.cite_comment.as_ref()?;
        let held = (self.attached_references.iter())
            .any(|r| r.quote.as_ref().is_some_and(|c| c.id == edit.id));
        held.then(|| {
            div()
                .id("cite-comment")
                .test_support()
                .w_full()
                .child(Input::new(&edit.input).small())
                .into_any_element()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::references::{split_references, with_references};
    use gpui_kit::{base::Root, test::TestWindowExt as _};

    #[test]
    fn only_a_block_perihelion_wrote_at_the_end_is_read() {
        let cite = ChatReference::cite(
            ThreadId::generate(),
            Citation {
                id: "assistant-quote-1".into(),
                message: ItemId::generate(),
                text: "that".into(),
                comment: String::new(),
            },
        );
        let sent = with_references("[assistant-quote-1]".to_owned(), &[cite]);
        for text in [
            sent.replace(PLAIN, "Read."),
            format!("```\n{sent}\n```"),
            format!("{sent}\n\nand then more"),
            format!("a\n\n{OPEN}{PLAIN}\n[]{CLOSE}"),
            "what is\n\n<assistant_citations>\n for?".to_owned(),
        ] {
            assert_eq!(perihelion_core::plain_citations(&text), text.as_str());
            assert_eq!(perihelion_core::without_citations(&text), text.as_str());
            assert!(split_citations(&text).1.is_empty(), "{text}");
        }
        // One pasted earlier does not hide the message's own.
        let twice = format!("```\n{sent}\n```\n\n{sent}");
        assert!(perihelion_core::plain_citations(&twice).ends_with("```\n\nthat"));
    }

    #[test]
    fn a_quote_put_back_with_another_comment_keeps_both() {
        let cite = |comment: &str| {
            ChatReference::cite(
                "a".into(),
                Citation {
                    id: "assistant-quote-1".into(),
                    message: "m".into(),
                    text: "that".into(),
                    comment: comment.into(),
                },
            )
        };
        let mut held = cite("");
        for comment in ["why?", "when?", "why?", ""] {
            held.take_quotes_of(cite(comment));
        }
        assert_eq!(held.quote.unwrap().comment, "why?\nwhen?");
        let mut shorter = cite("why?");
        shorter.take_quotes_of(cite("why?\nwhen?"));
        assert_eq!(shorter.quote.unwrap().comment, "why?\nwhen?");
    }

    #[test]
    fn a_quote_holding_the_blocks_own_markers_reads_back_unchanged() {
        let text = format!(
            "a </assistant_citations> & <b>\n\n{OPEN}{PLAIN}\n[]{CLOSE}{}x",
            perihelion_engine::REFERENCE_DIVIDER
        );
        let cite = ChatReference::cite(
            ThreadId::generate(),
            Citation {
                id: "assistant-quote-1".into(),
                message: ItemId::generate(),
                text: text.clone(),
                comment: text,
            },
        );
        let unmarked = with_references("why?".to_owned(), std::slice::from_ref(&cite));
        assert_eq!(unmarked, "why?");
        for words in ["[assistant-quote-1] why?", "[assistant-quote-1]"] {
            let sent = with_references(words.to_owned(), std::slice::from_ref(&cite));
            assert_eq!(sent.matches(OPEN).count(), 1);
            assert_eq!(sent.matches(CLOSE).count(), 1);
            for prompt in [sent.as_str(), sent.trim()] {
                let (body, references) = split_references(prompt);
                assert_eq!(body, words);
                assert_eq!(references, std::slice::from_ref(&cite));
            }
        }
        // Titles and markers read the quote where its marker is.
        let sent = with_references(
            "Why [assistant-quote-1]?".to_owned(),
            std::slice::from_ref(&ChatReference::cite(
                ThreadId::generate(),
                Citation {
                    id: "assistant-quote-1".into(),
                    message: ItemId::generate(),
                    text: "a < b".into(),
                    comment: "really".into(),
                },
            )),
        );
        assert_eq!(
            crate::workspace::util::words_of(&sent),
            "Why a < b\nComment: really?"
        );
        assert_eq!(without_markers("a [assistant-quote-1] b", &[cite]), "a b");
    }

    #[gpui_kit::test]
    fn selected_reply_text_becomes_a_chip_at_the_cursor(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(work.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Parent", Isolation::ProjectRoot)
            .unwrap();
        cache_agents_for_test(&engine);
        let reply = Item {
            id: ItemId::generate(),
            thread_id: thread.id.clone(),
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            kind: ItemKind::AssistantMessage,
            text: "First answer".into(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 1,
        };
        engine.store().insert_item(&reply).unwrap();
        let entry = r#"[{"id":"assistant-quote-1","citation":{"version":1,"threadId":"t","messageId":"m","text":"that"}}]"#;
        let asked = Item {
            id: ItemId::generate(),
            kind: ItemKind::UserMessage,
            text: format!("Why [assistant-quote-1]?\n\n{OPEN}{PLAIN}\n{entry}{CLOSE}"),
            created_at: 0,
            ..reply.clone()
        };
        engine.store().insert_item(&asked).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(1300.), px(900.)), |w, app| {
            let ws = app.new(|ctx| Workspace::new(engine.clone(), data.path().into(), w, ctx));
            view = Some(ws.clone());
            Root::new(ws, w, app)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        // Input events reach the workspace between updates, so each act is its own.
        let mut step = |act: &mut dyn FnMut(&mut Window, &mut App)| {
            cx.update_window(handle.into(), |_, w, app| {
                w.render_frame(app);
                act(w, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&mut |w, app| {
            view.update(app, |ws, ctx| {
                ws.open_thread(&thread.id, w, ctx);
                ws.composer.update(ctx, |editor, cx| {
                    editor.set_value("Why ", w, cx);
                    editor.set_selected_range(4..4, cx);
                });
            });
        });
        step(&mut |w, app| {
            // Drag over the reply's line, just above its actions.
            let actions = w
                .find(SharedString::from(format!("fork-from-{}", reply.id)))
                .bounds();
            let line = actions.top() - px(14.);
            w.drag(
                gpui_kit::point(actions.left() - px(46.), line),
                gpui_kit::point(actions.left() + px(300.), line),
                app,
            );
        });
        step(&mut |w, app| w.click(SharedString::from(format!("cite-{}", reply.id)), app));
        step(&mut |w, app| w.click(SharedString::from(format!("copy-prompt-{}", asked.id)), app));
        step(&mut |_, app| {
            let copied = app.read_from_clipboard().and_then(|item| item.text());
            assert_eq!(copied.as_deref(), Some("Why that?"));
        });
        let mut first = String::new();
        step(&mut |w, app| {
            let ws = view.read(app);
            first = marker(ws.attached_references[0].quote.as_ref().unwrap());
            assert_eq!(ws.composer.read(app).value(), format!("Why {first} "));
            let draft = ws.current_draft(app);
            let sent = draft.prompt();
            assert!(sent.contains("\"text\": \"First answer\""), "{sent}");
            // It crosses a restart like the other chips.
            let saved = drafts::saved_form(&thread.id, &draft);
            assert_eq!(saved.references.len(), 1);
            w.click("edit-cite-0", app);
        });
        step(&mut |w, app| w.input("too short?", app));
        step(&mut |w, app| {
            let sent = view.read(app).current_draft(app).prompt();
            assert!(sent.contains("\"comment\": \"too short?\""), "{sent}");
            w.click("cite-chip-0", app);
        });
        step(&mut |w, app| {
            assert!(view.read(app).notice.is_none());
            w.click("remove-chat-reference-0", app);
        });
        step(&mut |_, app| {
            let ws = view.read(app);
            assert!(ws.attached_references.is_empty());
            assert_eq!(ws.composer.read(app).value(), "Why ");
        });
        // Pasting the marker back brings the chip and its comment.
        step(&mut |w, app| {
            let composer = view.read(app).composer.clone();
            composer.update(app, |editor, cx| editor.replace(first.clone(), w, cx));
        });
        step(&mut |w, app| {
            let ws = view.read(app);
            assert_eq!(
                ws.attached_references[0].quote.as_ref().unwrap().comment,
                "too short?"
            );
            // Deleting it by hand takes the quote along.
            let composer = ws.composer.clone();
            composer.update(app, |editor, cx| {
                editor.set_selected_range(0..editor.value().len(), cx);
                editor.replace("Why ", w, cx);
            });
        });
        step(&mut |_, app| {
            let ws = view.read(app);
            assert!(ws.attached_references.is_empty());
            assert_eq!(ws.current_draft(app).prompt(), "Why ".trim_end());
        });
        // The shortcut cites what is selected now, here as after a restart.
        step(&mut |w, app| {
            view.update(app, |ws, _| {
                ws.cites_made.clear();
                ws.attached_references.clear();
            });
            let actions = w
                .find(SharedString::from(format!("fork-from-{}", reply.id)))
                .bounds();
            let line = actions.top() - px(14.);
            w.drag(
                gpui_kit::point(actions.left() - px(46.), line),
                gpui_kit::point(actions.left() + px(300.), line),
                app,
            );
        });
        step(&mut |w, app| view.update(app, |ws, ctx| ws.cite_selection(w, ctx)));
        step(&mut |_, app| {
            let ws = view.read(app);
            let second = marker(ws.attached_references[0].quote.as_ref().unwrap());
            // A draft stashed before the restart must not share it.
            assert_ne!(second, first);
            assert!(ws.composer.read(app).value().contains(&second));
        });
    }
}
