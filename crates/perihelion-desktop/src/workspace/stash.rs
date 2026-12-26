//! The prompt stash, as in T3 Code: Mod+S sets the composer aside, and in an
//! empty composer brings it back. It is written before the composer is emptied
//! and removed only after the composer holds it.

use super::*;
use gpui_kit::component::input::{
    DeleteToBeginningOfLine, DeleteToPreviousWordStart, Enter, Escape, MoveDown, MoveUp,
};
use gpui_kit::{base::TestSupportExt as _, component::WindowExt as _};
use perihelion_engine::StashedPrompt;

#[derive(Default)]
pub(super) struct StashState {
    /// Newest first.
    pub(super) list: Vec<StashedPrompt>,
    menu: Option<Menu>,
    /// A stash or a restore is being written.
    busy: bool,
}

/// The open list. Typing or leaving the chat closes it.
struct Menu {
    row: usize,
    thread: ThreadId,
    text: String,
}

impl StashState {
    pub(super) fn load(engine: &Engine) -> Self {
        Self {
            list: engine.stashed_prompts().unwrap_or_else(|_| {
                log::warn!("couldn't read the prompt stash");
                Vec::new()
            }),
            ..Self::default()
        }
    }
}

/// What a row says about a stashed prompt: its first words, or what it holds.
fn preview(prompt: &StashedPrompt) -> String {
    let count = |n: usize, one: &str| match n {
        1 => format!("1 {one}"),
        n => format!("{n} {one}s"),
    };
    let references: Vec<_> = (prompt.references.iter())
        .filter_map(|value| serde_json::from_value(value.clone()).ok())
        .collect();
    if let Some(line) = cite::written_out(&prompt.draft.text, &references)
        .lines()
        .find(|line| !line.trim().is_empty())
    {
        return line.trim().chars().take(90).collect();
    }
    let comments = prompt.draft.comments.len() + prompt.draft.comment_boxes.len();
    if !prompt.files.is_empty() {
        count(prompt.files.len(), "attachment")
    } else if comments > 0 {
        count(comments, "review comment")
    } else if !prompt.references.is_empty() {
        count(prompt.references.len(), "attached reference")
    } else {
        "Quoted reply".into()
    }
}

/// The composer with `restored` added below what it already holds.
fn merged(
    mut draft: ComposerDraft,
    restored: ComposerDraft,
    files: &[PathBuf],
    workdir: &std::path::Path,
) -> ComposerDraft {
    if draft.text.trim().is_empty() {
        draft.text = restored.text;
    } else if !restored.text.is_empty() {
        draft.text = format!("{}\n\n{}", draft.text.trim_end(), restored.text);
    }
    let pasted = crate::attachment_preview::pasted_root();
    for path in files {
        composer_attachments::add_attachment(
            &mut draft.files,
            &mut draft.attachment_origins,
            path,
            workdir,
            path.starts_with(&pasted),
        );
    }
    for reference in restored.references {
        match draft.references.iter_mut().find(|r| r.same(&reference)) {
            Some(held) => held.take_quotes_of(reference),
            None => draft.references.push(reference),
        }
    }
    draft.reply = draft.reply.or(restored.reply);
    draft.comments.extend(restored.comments);
    // One box is open per side; a second one's words become a comment.
    for open in restored.boxes {
        if !draft
            .boxes
            .iter()
            .any(|other| other.side.is_some() == open.side.is_some())
        {
            draft.boxes.push(open);
        } else if !open.text.trim().is_empty() {
            draft.comments.push(open);
        }
    }
    draft
}

impl Workspace {
    pub(super) fn stash_menu_row(&self, cx: &App) -> Option<usize> {
        let menu = self.stash.menu.as_ref()?;
        let open = self.open.as_ref()?;
        (open.thread.id == menu.thread
            && self.composer.read(cx).value() == menu.text.as_str()
            && !self.stash.list.is_empty())
        .then(|| menu.row.min(self.stash.list.len() - 1))
    }

    fn open_stash_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        self.stash.menu = Some(Menu {
            row: 0,
            thread: open.thread.id.clone(),
            text: self.composer.read(cx).value().to_string(),
        });
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    fn close_stash_menu(&mut self, cx: &mut Context<Self>) {
        self.stash.menu = None;
        cx.notify();
    }

    /// Mod+S in the composer.
    pub(super) fn stash_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.read(cx).is_composing()
            || window.has_active_dialog(cx)
            || self.model_menu_open
            || self.reference_picker.is_some()
        {
            return;
        }
        if self.stash_menu_row(cx).is_some() {
            return self.close_stash_menu(cx);
        }
        if self.suggestions_shown(cx) || self.stash.busy || self.still_attaching(cx) {
            return;
        }
        let draft = self.current_draft(cx);
        if !draft.is_empty() {
            self.stash_draft(draft, window, cx);
        } else if let [only] = self.stash.list.as_slice() {
            let id = only.id.clone();
            self.restore_stash(&id, window, cx);
        } else if !self.stash.list.is_empty() {
            self.open_stash_menu(window, cx);
        }
    }

    fn stash_draft(&mut self, draft: ComposerDraft, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread = open.thread.id.clone();
        let workdir = open.workdir.clone();
        // The source of a captured picture goes into the stash with its file.
        let sources = (draft.files.iter())
            .filter_map(|file| {
                let source = draft.attachment_origins.get(file)?.snap.as_deref()?;
                Some(perihelion_engine::SavedFile {
                    path: workdir.join(file),
                    copy: None,
                    snap: serde_json::to_string(source).ok(),
                })
            })
            .collect();
        let prompt = StashedPrompt {
            files: sources,
            project: open.project.name.clone(),
            thread: Some(thread.clone()),
            // The stash keeps every reference beside the draft, quoted ones too.
            draft: perihelion_engine::SavedComposerDraft {
                references: Vec::new(),
                ..drafts::saved_form(&thread, &draft)
            },
            references: draft
                .references
                .iter()
                .filter_map(|reference| serde_json::to_value(reference).ok())
                .collect(),
            ..StashedPrompt::default()
        };
        let files = draft
            .files
            .iter()
            .map(|file| {
                let path = workdir.join(file);
                let fleeting = self.may_not_last(&path, &workdir);
                (path, fleeting)
            })
            .collect();
        self.stash.busy = true;
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.stash_prompt(prompt, files) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.stash.busy = false;
                match result {
                    Ok(stashed) => {
                        this.stash.list.insert(0, stashed);
                        this.drop_stashed_draft(&thread, &draft, window, cx);
                    }
                    Err(error) => this.fail("Couldn't stash the prompt", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Empties wherever `draft` now is, unless it changed while being written.
    fn drop_stashed_draft(
        &mut self,
        thread: &ThreadId,
        draft: &ComposerDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on_screen = self
            .open
            .as_ref()
            .is_some_and(|open| &open.thread.id == thread);
        if on_screen && self.current_draft(cx) == *draft {
            for comment_box in [&self.diff_box, &self.file_box] {
                comment_box.update(cx, |comment_box, cx| comment_box.cancel(cx));
            }
            self.recalled_prompt = None;
            self.clear_composer(window, cx);
        } else if !on_screen && self.drafts.get(thread) == Some(draft) {
            self.drafts.remove(thread);
            self.persist_composer_draft(thread, &ComposerDraft::default());
        } else {
            self.notice = Some(
                "Stashed. The message changed meanwhile, so it was left in the composer.".into(),
            );
        }
    }

    fn restore_stash(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.stash.menu = None;
        let Some(open) = &self.open else { return };
        let Some(stashed) = self.stash.list.iter().find(|prompt| prompt.id == id) else {
            return;
        };
        if self.stash.busy {
            return;
        }
        self.stash.busy = true;
        let thread = open.thread.id.clone();
        let stashed = stashed.clone();
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (stashed, result) = cx
                .background_spawn(async move {
                    let result = engine.restore_stash_files(&stashed);
                    (stashed, result)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.stash.busy = false;
                match result {
                    Ok(()) => this.put_back_stash(&thread, stashed, window, cx),
                    Err(error) => this.fail("Couldn't restore the stashed prompt", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn put_back_stash(
        &mut self,
        thread: &ThreadId,
        stashed: StashedPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Another chat is on screen now: the stash keeps it.
        let Some(open) = self.open.as_ref().filter(|open| &open.thread.id == thread) else {
            return;
        };
        let had_reply = stashed.draft.reply.is_some();
        // The message can quote one thing: the present quote stays.
        let quoting = self.reply_draft.is_some();
        let mut restored = drafts::revive_draft(thread, stashed.draft.clone(), &open.items);
        restored.references = stashed
            .references
            .iter()
            .filter_map(|value| serde_json::from_value(value.clone()).ok())
            .collect();
        let other_quote = had_reply && quoting;
        if other_quote {
            self.notice = Some(
                "The composer already quotes a message, so the stashed quote was left out. \
                 The stash still holds it."
                    .into(),
            );
        } else if had_reply && restored.reply.is_none() {
            self.notice =
                Some("The quoted reply belongs to another chat, so it was left out.".into());
        }
        let files: Vec<PathBuf> = stashed.files.iter().map(|file| file.path.clone()).collect();
        let mut draft = merged(self.current_draft(cx), restored, &files, &open.workdir);
        for file in &stashed.files {
            composer_attachments::set_source(
                &mut draft.attachment_origins,
                &file.path,
                &open.workdir,
                file.snap.as_deref(),
            );
        }
        // Past a limit, it stays in the stash until there is room.
        if let Some(why) = composer_limits::over_limit(&draft.files, &open.workdir) {
            self.notice = Some(why.into());
            return;
        }
        self.recalled_prompt = None;
        self.apply_composer_draft(draft, true, window, cx);
        // The stash goes only once the draft holds what it held.
        if self.persist_composer_draft(thread, &self.current_draft(cx)) && !other_quote {
            self.drop_stash(&stashed.id, cx);
        }
    }

    fn drop_stash(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(ix) = self.stash.list.iter().position(|prompt| prompt.id == id) else {
            return;
        };
        let stashed = self.stash.list.remove(ix);
        let engine = self.engine.clone();
        cx.background_spawn(async move {
            if engine.remove_stashed_prompt(&stashed).is_err() {
                log::warn!("couldn't remove a stashed prompt");
            }
        })
        .detach();
        cx.notify();
    }

    /// Gives the open list its keys, which the composer would otherwise take,
    /// and draws it above `composer`.
    pub(super) fn with_stash(
        &self,
        composer: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        // The row, while the composer has the keys.
        let keys = |this: &Self, window: &Window, cx: &App| {
            let composer = this.composer.read(cx);
            this.stash_menu_row(cx).filter(|_| {
                composer.focus_handle(cx).is_focused(window) && !composer.is_composing()
            })
        };
        let step = move |this: &mut Self, by: usize, window: &Window, cx: &mut Context<Self>| {
            let Some(row) = keys(this, window, cx) else {
                return;
            };
            let len = this.stash.list.len();
            if let Some(menu) = &mut this.stash.menu {
                menu.row = (row + by) % len;
            }
            cx.stop_propagation();
            cx.notify();
        };
        let remove = move |this: &mut Self, window: &Window, cx: &mut Context<Self>| {
            if let Some(row) = keys(this, window, cx) {
                let id = this.stash.list[row].id.clone();
                this.drop_stash(&id, cx);
                cx.stop_propagation();
            }
        };
        div()
            .w_full()
            .capture_action(cx.listener(move |this, _: &MoveUp, window, cx| {
                let len = this.stash.list.len();
                step(this, len.saturating_sub(1), window, cx)
            }))
            .capture_action(
                cx.listener(move |this, _: &MoveDown, window, cx| step(this, 1, window, cx)),
            )
            .capture_action(cx.listener(move |this, enter: &Enter, window, cx| {
                if enter.shift || enter.secondary {
                    return;
                }
                if let Some(row) = keys(this, window, cx) {
                    let id = this.stash.list[row].id.clone();
                    this.restore_stash(&id, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(move |this, _: &Escape, window, cx| {
                if keys(this, window, cx).is_some() {
                    this.close_stash_menu(cx);
                    cx.stop_propagation();
                }
            }))
            // Mod+Backspace: the line on macOS, the word elsewhere.
            .capture_action(
                cx.listener(move |this, _: &DeleteToBeginningOfLine, window, cx| {
                    remove(this, window, cx)
                }),
            )
            .capture_action(
                cx.listener(move |this, _: &DeleteToPreviousWordStart, window, cx| {
                    remove(this, window, cx)
                }),
            )
            .children(self.render_stash(cx))
            .child(composer)
    }

    fn render_stash(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self.stash.list.len();
        if count == 0 {
            return None;
        }
        let palette = theme::palette(cx);
        let muted = cx.theme().muted_foreground;
        let highlighted = self.stash_menu_row(cx);
        let now = now_ms();
        let badge = h_flex().w_full().justify_end().child(
            Button::new("stash-badge")
                .ghost()
                .xsmall()
                .icon(IconName::Bookmark)
                .label(format!("Stash {count}"))
                .accessibility_label(format!("Stashed prompts: {count}. Open stash."))
                .tooltip("Prompts set aside for later")
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.stash_menu_row(cx).is_some() {
                        this.close_stash_menu(cx);
                    } else {
                        this.open_stash_menu(window, cx);
                    }
                })),
        );
        let list = highlighted.map(|highlighted| {
            v_flex()
                .id("stash-menu")
                .test_support()
                .w_full()
                .max_h(px(240.))
                .overflow_y_scroll()
                .p_1()
                .mb_1()
                .rounded(px(12.))
                .border_1()
                .border_color(cx.theme().border)
                .bg(palette.surface)
                .children(self.stash.list.iter().enumerate().map(|(row, prompt)| {
                    let text = preview(prompt);
                    let restore = prompt.id.clone();
                    let remove = prompt.id.clone();
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .px_1()
                        .rounded(cx.theme().radius)
                        .when(row == highlighted, |line| line.bg(palette.inset))
                        .child(
                            Button::new(SharedString::from(format!("stash-restore-{row}")))
                                .ghost()
                                .small()
                                .flex_1()
                                .min_w_0()
                                .accessibility_label(format!("Restore stashed prompt: {text}"))
                                .child(div().w_full().min_w_0().truncate().child(text.clone()))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.restore_stash(&restore, window, cx)
                                })),
                        )
                        .child(div().flex_none().text_xs().text_color(muted).child(format!(
                            "{} · {}",
                            prompt.project,
                            util::age(now, prompt.created_at)
                        )))
                        .child(
                            Button::new(SharedString::from(format!("stash-remove-{row}")))
                                .ghost()
                                .xsmall()
                                .icon(IconName::X)
                                .accessibility_label("Delete stashed prompt")
                                .tooltip("Delete stashed prompt")
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.drop_stash(&remove, cx)),
                                ),
                        )
                }))
        });
        Some(
            v_flex()
                .w_full()
                .children(list)
                .child(badge)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::references::ChatReference;
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn mod_s_stashes_the_composer_and_brings_it_back(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let save = if cfg!(target_os = "macos") {
            "cmd-s"
        } else {
            "ctrl-s"
        };
        let pasted = tempfile::tempdir().unwrap();
        let file = pasted.path().join("note.txt");
        std::fs::write(&file, "kept").unwrap();
        let type_in = |text: &str, cx: &mut TestAppContext| {
            cx.update_window(window, |_, w, app| {
                owner.update(app, |view, cx| {
                    view.composer.update(cx, |input, cx| {
                        input.focus(w, cx);
                        input.set_value(text.to_owned(), w, cx);
                    });
                });
                w.render_frame(app);
            })
            .unwrap();
        };
        let press = |key: &str, cx: &mut TestAppContext| {
            cx.update_window(window, |_, w, app| {
                w.press(key, app);
                w.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let shown = |cx: &mut TestAppContext| cx.update(|app| owner.read(app).current_draft(app));
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                view.attached_files
                    .push(file.to_string_lossy().into_owned());
            });
            w.render_frame(app);
        })
        .unwrap();

        type_in("first", cx);
        press(save, cx);
        assert!(shown(cx).is_empty());
        // The temporary file goes; the stash kept its own copy.
        std::fs::remove_file(&file).unwrap();
        press(save, cx);
        assert_eq!(shown(cx).text, "first");
        assert_eq!(shown(cx).files, [file.to_string_lossy()]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "kept");
        cx.update(|app| assert!(owner.read(app).stash.list.is_empty()));

        press(save, cx);
        type_in("second", cx);
        press(save, cx);
        cx.update(|app| {
            let view = owner.read(app);
            assert_eq!(view.stash.list.len(), 2);
            assert_eq!(view.engine.stashed_prompts().unwrap().len(), 2);
        });
        // Two of them: the list opens, Escape closes it, and Enter restores.
        press(save, cx);
        cx.update(|app| assert!(owner.read(app).stash_menu_row(app).is_some()));
        press("escape", cx);
        cx.update(|app| assert!(owner.read(app).stash_menu_row(app).is_none()));
        press(save, cx);
        press("down", cx);
        press("enter", cx);
        assert_eq!(shown(cx).text, "first");
        cx.update(|app| {
            let view = owner.read(app);
            assert_eq!(view.stash.list.len(), 1);
            assert_eq!(view.stash.list[0].draft.text, "second");
        });
    }

    #[gpui_kit::test]
    fn drafts_and_restored_stashes_keep_their_files(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("pasted-text.txt");
        std::fs::write(&file, "kept").unwrap();
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.settings.recover_composer_drafts = true;
                view.engine
                    .update_settings(|s| s.recover_composer_drafts = true)
                    .unwrap();
                view.open_thread(&ids[0], w, cx);
                view.attached_files = vec![file.to_string_lossy().into_owned()];
                view.flush_composer_draft(cx);
                std::fs::remove_file(&file).unwrap();
                let draft = view.restore_composer_draft(&ids[0], &[]);
                assert_eq!(draft.files, [file.to_string_lossy()]);
                assert_eq!(std::fs::read_to_string(&file).unwrap(), "kept");
                view.stash_key(w, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        std::fs::remove_file(&file).unwrap();
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| view.stash_key(w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        // The stash and its copy are gone: the draft has its own.
        std::fs::remove_file(&file).unwrap();
        cx.update(|app| {
            let view = owner.read(app);
            assert!(view.engine.stashed_prompts().unwrap().is_empty());
            let draft = view.restore_composer_draft(&ids[0], &[]);
            assert_eq!(draft.files, [file.to_string_lossy()]);
        });
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "kept");
    }

    #[gpui_kit::test]
    fn a_stashed_quote_never_vanishes(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                let quote = |text: &str| {
                    perihelion_core::ReplyContext::from_source(&Item {
                        id: ItemId::generate(),
                        thread_id: ids[0].clone(),
                        run_id: None,
                        run_ordinal: 0,
                        session_id: None,
                        kind: ItemKind::AssistantMessage,
                        text: text.into(),
                        detail: None,
                        status: ItemStatus::Completed,
                        run_status: None,
                        created_at: 1,
                    })
                    .unwrap()
                };
                view.reply_draft = Some(reply::ReplyDraft {
                    thread: ids[0].clone(),
                    source: quote("present"),
                });
                let mut stashed = StashedPrompt::default();
                stashed.draft.text = "later".into();
                stashed.draft.reply = Some(quote("stashed"));
                view.stash.list = vec![stashed.clone()];
                view.put_back_stash(&ids[0], stashed, w, cx);
                assert_eq!(view.reply_draft.as_ref().unwrap().source.excerpt, "present");
                assert_eq!(view.composer.read(cx).value(), "later");
                assert!(view.notice.as_ref().unwrap().contains("already quotes"));
                assert_eq!(view.stash.list.len(), 1);
            });
        })
        .unwrap();
    }

    #[test]
    fn rows_read_a_quote_where_its_marker_is() {
        let cite = ChatReference::cite(
            "a".into(),
            super::super::cite::Citation {
                id: "assistant-quote-1".into(),
                message: "m".into(),
                text: "that".into(),
                comment: String::new(),
            },
        );
        let draft = ComposerDraft {
            text: "why [assistant-quote-1]".into(),
            references: vec![cite.clone()],
            ..ComposerDraft::default()
        };
        assert_eq!(draft.label().unwrap(), "why that");
        let stashed = StashedPrompt {
            draft: super::super::drafts::saved_form(&"a".into(), &draft),
            references: vec![serde_json::to_value(&cite).unwrap()],
            ..StashedPrompt::default()
        };
        assert_eq!(preview(&stashed), "why that");
        let queued = super::super::queue::QueuedPrompt {
            fresh: false,
            agent: None,
            id: 1,
            thread_id: "a".into(),
            draft,
        };
        assert_eq!(queued.preview(), "why that");
    }

    #[test]
    fn a_restored_reference_is_found_by_what_it_names() {
        let chip = |source: &str, quotes: &[&str], number: Option<u64>| -> ChatReference {
            serde_json::from_value(serde_json::json!({
                "source": source,
                "title": "t",
                "messages": quotes
                    .iter()
                    .map(|text| serde_json::json!({
                        "kind": perihelion_core::ItemKind::UserMessage,
                        "text": text,
                        "truncated": false,
                    }))
                    .collect::<Vec<_>>(),
                "pull": number.map(|number| serde_json::json!({
                    "number": number, "url": source, "title": "t", "state": "",
                    "draft": false, "head": "", "base": "",
                })),
            }))
            .unwrap()
        };
        let draft = |references| ComposerDraft {
            references,
            ..ComposerDraft::default()
        };
        let pull = "https://github.com/up/r/pull/7";
        let held = draft(vec![chip("a", &[], None), chip(pull, &[], Some(7))]);
        let restored = draft(vec![
            chip("a", &["kept"], None),
            chip("https://github.com/Up/R/pull/7/", &[], Some(7)),
        ]);
        let merged = merged(held, restored, &[], std::path::Path::new("/"));
        assert_eq!(
            merged.references,
            [chip("a", &["kept"], None), chip(pull, &[], Some(7))]
        );
    }
}
