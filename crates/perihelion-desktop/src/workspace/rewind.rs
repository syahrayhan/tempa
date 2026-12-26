//! Rewinding the open thread to before one of the user's messages, with or
//! without putting the files back.

use super::*;

/// What a rewind under way was asked with.
struct Rewinding {
    thread_id: ThreadId,
    title: String,
    reply: Option<reply::ReplyDraft>,
    restore_files: bool,
    /// What the composer held when it was asked.
    typed: SharedString,
}

impl Workspace {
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
        // Every repository the files can be put back in.
        let mut folders = Vec::new();
        if restore_files {
            folders.push(open.workdir.clone());
            for (_, at) in self.review_repositories() {
                if !folders.contains(&at) {
                    folders.push(at);
                }
            }
        }
        let busy = self.git_busy.read(cx);
        if folders.iter().any(|folder| busy.contains(folder)) {
            self.notice = Some(ANOTHER_GIT_STEP.into());
            cx.notify();
            return;
        }
        let thread_id = open.thread.id.clone();
        let title = open.thread.title.clone();
        let reply = open
            .items
            .iter()
            .find(|item| &item.id == item_id)
            .and_then(|item| perihelion_core::ReplyContext::from_detail(item.detail.as_ref()))
            .map(|source| reply::ReplyDraft {
                thread: thread_id.clone(),
                source,
            });
        let asked = Rewinding {
            thread_id: thread_id.clone(),
            title,
            reply,
            restore_files,
            typed: self.composer.read(cx).value(),
        };
        // Only the store changes: done at once.
        if !restore_files {
            let rewound = self.engine.rewind_thread(&thread_id, item_id, false);
            self.finish_rewind(asked, rewound, window, cx);
            return;
        }
        // Restoring takes git a while in every repository. Until it is done the
        // chat takes no message and no git step starts in them.
        self.git_busy.update(cx, |busy, cx| {
            busy.extend(folders.iter().cloned());
            cx.notify();
        });
        self.preparing.insert(thread_id.clone());
        self.rewinding.insert(thread_id.clone());
        cx.notify();
        let engine = self.engine.clone();
        let busy = self.git_busy.clone();
        let item_id = item_id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let id = thread_id.clone();
            let rewound = cx
                .background_spawn(async move { engine.rewind_thread(&id, &item_id, true) })
                .await;
            for folder in &folders {
                release_git(&busy, folder, cx);
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.preparing.remove(&thread_id);
                this.rewinding.remove(&thread_id);
                this.finish_rewind(asked, rewound, window, cx);
            });
        })
        .detach();
    }

    /// Shows what a rewind did, also when its chat is no longer on screen.
    fn finish_rewind(
        &mut self,
        asked: Rewinding,
        rewound: perihelion_engine::Result<perihelion_engine::Rewind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let thread_id = asked.thread_id;
        let rewind = match rewound {
            Ok(rewind) => rewind,
            Err(error) => {
                self.fail_and_keep("Couldn't rewind the thread", error);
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
        let shown = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == thread_id);
        let mut done = rewind_notice(&rewind, asked.restore_files);
        if shown {
            self.reload_open_thread();
            self.revision += 1;
        }
        // The message goes back into the box, unless something was typed there
        // meanwhile or another chat is on screen: then it is kept for the chat.
        if shown && self.composer.read(cx).value() == asked.typed {
            self.reply_draft = asked.reply;
            self.notice = None;
            self.put_back_in_composer(&rewind.text, window, cx);
            // What could not be put back is said too.
            if let Some(left_out) = self.notice.take() {
                done = format!("{done} {left_out}");
            }
        } else {
            let text = rewind.text.strip_prefix(PLAN_PREFIX);
            let text = text.unwrap_or(&rewind.text);
            let (text, comments) = crate::review_comment::split_comments(text);
            let (text, references) = super::references::split_references(text);
            let draft = ComposerDraft {
                text: text.to_owned(),
                comments,
                references,
                reply: asked.reply,
                ..ComposerDraft::default()
            };
            self.recover_draft(&thread_id, draft, window, cx);
            if !shown {
                done = format!("{}: {done}", asked.title);
            }
        }
        match rewind.failed.is_empty() {
            true => self.notice = Some(done.into()),
            false => self.keep_line(super::toasts::Kind::Warning, done),
        }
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
        // The text was replaced, and setting it tells nobody.
        self.sync_cites(cx);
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
            " Some repositories were not rewound, so {keeps} the changes: {}. Each had \
             no snapshot from before these turns, has no worktree of this chat or is no \
             longer linked. Check the uncommitted changes there.",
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
    use gpui_kit::{TestAppContext, base::Root, size};
    use perihelion_core::RunStatus;

    #[gpui_kit::test]
    fn a_rewind_holds_every_repository_and_ends_well_in_a_chat_left_meanwhile(
        cx: &mut TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let [app_dir, api_dir] = ["app", "api"].map(|name| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            perihelion_git::init_repository(&dir).unwrap();
            std::fs::write(dir.join("a.txt"), "before").unwrap();
            perihelion_git::commit_all(&dir, "init").unwrap();
            dir
        });
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(&app_dir).unwrap();
        engine.link_repo(&project.id, &api_dir).unwrap();
        let new = |title: &str| {
            engine
                .create_thread(&project.id, title, Isolation::Worktree)
                .unwrap()
        };
        let (left, shown) = (new("Left"), new("Shown").id);
        let app_dir = PathBuf::from(left.worktree_path.clone().unwrap());
        let api_dir = engine.thread_repos(&left).unwrap().remove(0).path;
        let left = left.id;
        let choice = engine.workspace_agents().remove(0);
        engine.begin_turn(&left, &choice, "first", false).unwrap();
        let store = engine.store();
        for run in store.list_runs(&left).unwrap() {
            store.finish_run(&run.id, RunStatus::Completed, 2).unwrap();
        }
        store
            .modify_thread(&left, |thread| thread.status = ThreadStatus::Idle)
            .unwrap();
        for dir in [&app_dir, &api_dir] {
            std::fs::write(dir.join("a.txt"), "after").unwrap();
        }
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = owner.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |ws, cx| ws.open_thread(&left, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |ws, cx| {
                let sent = ws.open.as_ref().unwrap().items[0].id.clone();
                ws.rewind_to(&sent, true, window, cx);
                // Under way: every repository is held and the chat is busy.
                let busy = ws.git_busy.read(cx);
                assert!(busy.contains(&app_dir) && busy.contains(&api_dir));
                assert!(ws.preparing_open());
                assert!(!ws.send(window, cx));
                ws.fork(window, cx);
                assert_eq!(ws.open.as_ref().unwrap().thread.id, left);
                ws.open_thread(&shown, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |ws, cx| {
                assert!(ws.git_busy.read(cx).is_empty() && ws.preparing.is_empty());
                for dir in [&app_dir, &api_dir] {
                    assert_eq!(
                        std::fs::read_to_string(dir.join("a.txt")).unwrap(),
                        "before"
                    );
                }
                let notice = ws.notice.as_ref().unwrap().to_string();
                assert!(notice.starts_with("Left: Rewound 1 turn"), "{notice}");
                assert_eq!(ws.composer.read(cx).value().as_str(), "");
                ws.open_thread(&left, window, cx);
                assert_eq!(ws.composer.read(cx).value().as_str(), "first");
            });
        })
        .unwrap();
    }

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
        assert!(rewind_notice(&partly, true).contains("so it keeps the changes: api."));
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
