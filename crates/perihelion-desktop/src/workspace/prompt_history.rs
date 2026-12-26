//! The up arrow in an empty message brings back what was sent before in this
//! chat, and the down arrow goes on to newer messages, as in T3 Code.

use super::*;

/// The sent message now in the composer, and its text when it came back.
pub(super) type Recalled = (ItemId, String);

/// One step through the messages the user sent, from `at` while the composer
/// still says the same. `Some(None)` is the empty composer after the newest one.
fn step(
    items: &[Item],
    at: Option<&Recalled>,
    draft: &str,
    back: bool,
) -> Option<Option<Recalled>> {
    let mut sent: Vec<(&ItemId, String)> = Vec::new();
    for item in items.iter().filter(|i| i.kind == ItemKind::UserMessage) {
        let text = item.text.strip_prefix(PLAN_PREFIX).unwrap_or(&item.text);
        // Comments quote lines that may have changed; they do not come back.
        let text = crate::review_comment::split_comments(text).0;
        let (text, references) = super::references::split_references(text);
        // Cited words do not come back either, so their markers go.
        let text = super::cite::without_markers(text, &references);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        // Sent twice in a row, it counts once.
        if sent.last().is_some_and(|(_, last)| last == text) {
            sent.pop();
        }
        sent.push((&item.id, text.to_owned()));
    }
    let now = at.filter(|(_, text)| text == draft).and_then(|(id, text)| {
        sent.iter()
            .position(|(sent, _)| *sent == id)
            .or_else(|| sent.iter().rposition(|(_, sent)| sent == text))
    });
    let next = match (now, back) {
        (None, true) if draft.is_empty() => sent.len().checked_sub(1)?,
        (None, _) => return None,
        (Some(now), true) => now.checked_sub(1)?,
        (Some(now), false) if now + 1 == sent.len() => return Some(None),
        (Some(now), false) => now + 1,
    };
    let (id, text) = sent.swap_remove(next);
    Some(Some((id.clone(), text)))
}

impl Workspace {
    /// Steps through the sent messages when the caret can't go further `back`
    /// (up) or forward (down). False leaves the key to the text.
    pub(super) fn recall_prompt(
        &mut self,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(open) = &self.open else { return false };
        // Files, chats and replies belong to the message being written.
        if !self.attached_files.is_empty()
            || !self.attached_references.is_empty()
            || self.reply_draft.is_some()
        {
            return false;
        }
        let composer = self.composer.read(cx);
        let rows = composer.display_map();
        let row = rows.offset_to_display_row(composer.cursor(), false);
        let edge = match back {
            true => row == 0,
            false => row + 1 >= rows.display_row_count(),
        };
        if !edge {
            return false;
        }
        let draft = composer.value();
        let Some(next) = step(&open.items, self.recalled_prompt.as_ref(), &draft, back) else {
            return false;
        };
        let text = next.as_ref().map_or("", |(_, text)| text).to_owned();
        // A message that ends in a command does not open the list.
        self.suggestion_menu.dismissed =
            suggestions::trigger_at(&text, text.len()).map(|trigger| trigger.range.start);
        self.composer.update(cx, |state, cx| {
            let end = text.len();
            state.set_value(text, window, cx);
            state.set_selected_range(end..end, cx);
        });
        self.recalled_prompt = next;
        self.schedule_composer_draft_save(cx);
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_history_steps_through_what_was_sent() {
        let mut items: Vec<Item> = Vec::new();
        for (kind, text) in [
            (ItemKind::UserMessage, "first".to_owned()),
            (ItemKind::AssistantMessage, "an answer".to_owned()),
            (ItemKind::UserMessage, format!("{PLAN_PREFIX}second")),
            (ItemKind::UserMessage, "second".to_owned()),
            (ItemKind::UserMessage, "  ".to_owned()),
        ] {
            items.push(Item {
                id: ItemId::generate(),
                thread_id: ThreadId::generate(),
                run_id: None,
                run_ordinal: 1,
                session_id: None,
                kind,
                text,
                detail: None,
                status: ItemStatus::Completed,
                run_status: None,
                created_at: 0,
            });
        }
        let walk = |at: Option<&Recalled>, draft: &str, back| step(&items, at, draft, back);

        // Only an empty message starts it.
        assert_eq!(walk(None, "typed", true), None);
        assert_eq!(walk(None, "", false), None);
        let second = walk(None, "", true).unwrap().unwrap();
        assert_eq!(second, (items[3].id.clone(), "second".to_owned()));
        let first = walk(Some(&second), "second", true).unwrap().unwrap();
        assert_eq!(first.1, "first");
        assert_eq!(walk(Some(&first), "first", true), None);
        assert_eq!(
            walk(Some(&first), "first", false),
            Some(Some(second.clone()))
        );
        // Past the newest message the composer is empty again.
        assert_eq!(walk(Some(&second), "second", false), Some(None));
        // An edited message is the user's own text now.
        assert_eq!(walk(Some(&second), "second one", true), None);
        // From another chat, or taken out by a rewind: found again by its text.
        let gone = (ItemId::generate(), "second".to_owned());
        assert_eq!(walk(Some(&gone), "second", true), Some(Some(first)));
    }

    #[gpui_kit::test]
    fn arrows_reach_the_history_only_at_the_edge_of_the_text(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let (view, window, ids, _dirs) = shortcuts::tests::window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| {
                let sent = |text: &str| Item {
                    id: ItemId::generate(),
                    thread_id: ids[0].clone(),
                    run_id: None,
                    run_ordinal: 1,
                    session_id: None,
                    kind: ItemKind::UserMessage,
                    text: text.to_owned(),
                    detail: None,
                    status: ItemStatus::Completed,
                    run_status: None,
                    created_at: 0,
                };
                view.open.as_mut().unwrap().items = vec![sent("older"), sent("one\ntwo /plan")];
                view.composer.update(cx, |state, cx| state.focus(w, cx));
            });
            w.render_frame(app);
            let mut press = |key: &str| {
                w.press(key, app);
                w.render_frame(app);
                let view = view.read(app);
                (
                    view.composer.read(app).value().to_string(),
                    w.try_find("composer-suggestions").is_some(),
                )
            };
            let newest = ("one\ntwo /plan".to_owned(), false);
            assert_eq!(press("up"), newest);
            // Up goes through the lines of the message first.
            assert_eq!(press("up"), newest);
            assert_eq!(press("up").0, "older");
            assert_eq!(press("up").0, "older");
            assert_eq!(press("down"), newest);
            assert_eq!(press("down").0, "");
            assert_eq!(press("down").0, "");
        })
        .unwrap();
    }
}
