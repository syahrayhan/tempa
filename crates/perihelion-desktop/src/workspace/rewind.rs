//! Rewinding the open thread to before one of the user's messages, with or
//! without putting the files back.

use super::*;

impl Workspace {
    /// Whether rewinding to the user message `item_id` would also take out
    /// later turns, which is worth a confirmation.
    pub(super) fn rewind_drops_later_turns(open: &OpenThread, item_id: &ItemId) -> bool {
        let Some(ordinal) = open
            .items
            .iter()
            .find(|item| item.id == *item_id)
            .map(|item| item.run_ordinal)
        else {
            return false;
        };
        open.items.iter().any(|item| item.run_ordinal > ordinal)
    }

    /// Asks before a rewind that loses later turns or touches files, then
    /// rewinds.
    pub(super) fn ask_rewind(
        owner: &WeakEntity<Self>,
        item_id: ItemId,
        restore_files: bool,
        drops_later: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if !restore_files && !drops_later {
            let _ = owner.update(cx, |this, cx| this.rewind_to(&item_id, false, window, cx));
            return;
        }
        let owner = owner.clone();
        crate::motion::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            let item_id = item_id.clone();
            let alert = if restore_files {
                alert
                    .title("Rewind chat and files?")
                    .description(
                        "This message and everything after it leave the thread, and the \
                         working tree goes back to how it was before the message. Files \
                         changed since then are overwritten or deleted.",
                    )
                    .ok_text("Rewind both")
                    .ok_variant(ButtonVariant::Danger)
            } else {
                alert
                    .title("Edit from here?")
                    .description(
                        "This message and everything after it leave the thread, and the \
                         message goes back in the box to edit. Files stay as they are.",
                    )
                    .ok_text("Edit from here")
            };
            alert.confirm().on_ok(move |_, window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.rewind_to(&item_id, restore_files, window, cx)
                });
                true
            })
        });
    }

    /// Rewinds the open thread to just before `item_id` and puts that message
    /// back in the composer.
    pub(super) fn rewind_to(
        &mut self,
        item_id: &ItemId,
        restore_files: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        if open.running.is_some() || self.preparing.contains(&open.thread.id) {
            self.notice = Some("Stop the agent before rewinding.".into());
            cx.notify();
            return;
        }
        // The restore runs right here, so nothing can start a git step until it is done.
        let repos = self.review_repositories();
        let busy = self.git_busy.read(cx);
        if restore_files
            && (busy.contains(&open.workdir) || repos.iter().any(|(_, at)| busy.contains(at)))
        {
            self.notice = Some(ANOTHER_GIT_STEP.into());
            cx.notify();
            return;
        }
        let thread_id = open.thread.id.clone();
        let reply = open
            .items
            .iter()
            .find(|item| &item.id == item_id)
            .and_then(|item| perihelion_core::ReplyContext::from_detail(item.detail.as_ref()))
            .map(|source| reply::ReplyDraft {
                thread: thread_id.clone(),
                source,
            });
        let rewind = match self
            .engine
            .rewind_thread(&thread_id, item_id, restore_files)
        {
            Ok(rewind) => rewind,
            Err(error) => {
                self.fail("Couldn't rewind the thread", error);
                cx.notify();
                return;
            }
        };
        // The agent still remembers the turns that are gone: start it afresh.
        let keys: Vec<String> = self
            .live
            .iter()
            .filter(|(_, live)| live.thread_id == thread_id)
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            if let Some(live) = self.live.remove(&key) {
                live.connection.shutdown();
            }
        }
        self.reload_open_thread();
        self.reply_draft = reply;
        self.notice = None;
        self.put_back_in_composer(&rewind.text, window, cx);
        // What could not be put back is said too.
        let done = rewind_notice(&rewind, restore_files);
        self.notice = Some(match self.notice.take() {
            Some(left_out) => format!("{done} {left_out}").into(),
            None => done.into(),
        });
        self.revision += 1;
        cx.notify();
    }

    /// Puts a sent message in the composer to change it: its words, and its comments as chips.
    pub(super) fn put_back_in_composer(
        &mut self,
        sent: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = sent.strip_prefix(PLAN_PREFIX).unwrap_or(sent);
        let (text, comments) = crate::review_comment::split_comments(text);
        let (text, references) = super::references::split_references(text);
        for reference in references {
            match (self.attached_references.iter_mut()).find(|r| r.same(&reference)) {
                Some(held) => held.take_quotes_of(reference),
                None => self.attached_references.push(reference),
            }
        }
        self.drop_unusable_references(cx);
        self.review_comments.update(cx, |list, cx| {
            list.splice(0..0, comments);
            cx.notify();
        });
        self.composer.update(cx, |state, cx| {
            state.set_value(text.to_owned(), window, cx);
            state.set_selected_range(text.len()..text.len(), cx);
            state.focus(window, cx);
        });
        self.flush_composer_draft(cx);
    }
}

/// What a finished rewind tells the user.
pub(super) fn rewind_notice(rewind: &perihelion_engine::Rewind, restore_files: bool) -> String {
    let turns = match rewind.runs_removed {
        1 => "1 turn".to_string(),
        n => format!("{n} turns"),
    };
    let mut done = match (restore_files, rewind.files_restored) {
        (true, _) if !rewind.failed.is_empty() => format!("Rewound {turns}."),
        (true, true) => format!("Rewound {turns} and put the files back."),
        (true, false) => {
            format!(
                "Rewound {turns}. There was no checkpoint for that message, so files are unchanged."
            )
        }
        (false, _) => format!("Rewound {turns}. Edit the message and send it again."),
    };
    if !rewind.left_alone.is_empty() {
        let keeps = match rewind.left_alone.len() {
            1 => "it keeps",
            _ => "they keep",
        };
        done.push_str(&format!(
            " Some repositories were not rewound: {} had no snapshot from before these \
             turns, so {keeps} the changes. Check the uncommitted changes there.",
            rewind.left_alone.join(", ")
        ));
    }
    for (name, error) in &rewind.failed {
        done.push_str(&format!(
            " Restoring {name} failed, so only some of its files may be back ({error}). \
             Check the uncommitted changes there."
        ));
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewind_notice_says_what_happened_to_the_files() {
        let rewind = |runs, files| perihelion_engine::Rewind {
            text: String::new(),
            runs_removed: runs,
            files_restored: files,
            left_alone: Vec::new(),
            failed: Vec::new(),
        };
        assert_eq!(
            rewind_notice(&rewind(1, true), true),
            "Rewound 1 turn and put the files back."
        );
        assert!(rewind_notice(&rewind(3, false), true).contains("no checkpoint"));
        let mut partly = rewind(1, true);
        partly.left_alone = vec!["api".into()];
        assert!(rewind_notice(&partly, true).contains("api had no snapshot"));
        let mut half = rewind(1, false);
        half.failed = vec![("web".into(), "disk full".into())];
        let told = rewind_notice(&half, true);
        assert!(told.contains("Restoring web failed") && told.contains("disk full"));
        assert!(!told.contains("unchanged"), "{told}");
        assert_eq!(
            rewind_notice(&rewind(2, false), false),
            "Rewound 2 turns. Edit the message and send it again."
        );
    }
}
