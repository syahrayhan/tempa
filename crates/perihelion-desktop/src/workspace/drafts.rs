//! The editor holds one visible draft; navigation parks its text and attachments
//! together. A failed submission is editable input, never another queued send.

use super::*;
use crate::review_comment::ReviewComment;
use perihelion_core::ReplyContext;
use perihelion_engine::SavedComposerDraft;

const DRAFT_SAVE_DELAY: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ComposerDraft {
    pub(super) text: String,
    pub(super) files: Vec<String>,
    pub(super) attachment_origins: composer_attachments::AttachmentOrigins,
    pub(super) references: Vec<references::ChatReference>,
    pub(super) reply: Option<reply::ReplyDraft>,
    pub(super) comments: Vec<crate::review_comment::ReviewComment>,
    /// Comments still being typed: the lines and the text so far.
    pub(super) boxes: Vec<crate::review_comment::ReviewComment>,
}

impl ComposerDraft {
    pub(super) fn is_empty(&self) -> bool {
        self.text.is_empty()
            && self.files.is_empty()
            && self.references.is_empty()
            && self.reply.is_none()
            && self.comments.is_empty()
            && self.boxes.is_empty()
    }

    /// What tells it from other drafts: its first line, else how much is
    /// attached. None without either.
    pub(super) fn label(&self) -> Option<SharedString> {
        let text = cite::written_out(self.text.trim(), &self.references);
        if let Some(line) = text.lines().next() {
            return Some(line.to_owned().into());
        }
        let attached = self.files.len()
            + self.references.len()
            + self.comments.len()
            + self.boxes.len()
            + usize::from(self.reply.is_some());
        match attached {
            0 => None,
            1 => Some("1 attachment".into()),
            count => Some(format!("{count} attachments").into()),
        }
    }

    /// Whether it may be sent: words, review comments, an attached reference or a
    /// recording.
    pub(super) fn says_something(&self) -> bool {
        !self.text.trim().is_empty()
            || !self.comments.is_empty()
            || !self.references.is_empty()
            || self
                .files
                .iter()
                .any(|file| util::is_wav(std::path::Path::new(file)))
    }

    pub(super) fn prompt(&self) -> String {
        let prompt = references::with_references(
            with_attachments(self.text.trim(), &self.files),
            &self.references,
        );
        crate::review_comment::with_comments(prompt, &self.comments)
    }
}

/// Generated instructions already have their final text. A submission from the
/// editor also carries the original whitespace and removable attachment chips.
pub(super) enum TurnMessage {
    Text(String),
    /// Words the user wrote somewhere else than the chat's composer.
    Typed(String),
    /// What was queued for the chat: `text` as it is sent, `asked` as it was
    /// queued.
    Request {
        text: String,
        asked: String,
        /// `send --fresh`: it starts a new session, as `/clear` does.
        fresh: bool,
    },
    /// Perihelion's own message that carries the chat on without the user.
    CarryOn(String),
    /// The prompt of a claimed scheduled run. It leaves the chat's composer,
    /// drafts, queue and planned resume alone.
    Task(Box<perihelion_engine::TaskDispatch>),
    /// The `/compact` of an idle chat, and why. It leaves the same alone.
    Compact(perihelion_engine::IdleCompaction),
    Composer(ComposerDraft),
    /// The user decided to send earlier, but automatic dispatch is not a fresh
    /// scroll gesture and must not move a reader who has since navigated.
    /// `true` when it was sent with `/clear` armed.
    Queued(ComposerDraft, bool),
}

impl From<String> for TurnMessage {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl TurnMessage {
    /// Only what the user typed may run a command or skill: never a prompt
    /// Perihelion or another agent wrote.
    pub(super) fn is_typed(&self) -> bool {
        !matches!(
            self,
            Self::Text(_) | Self::Request { .. } | Self::CarryOn(_) | Self::Compact(_)
        )
    }

    pub(super) fn into_parts(self) -> (String, Option<ComposerDraft>, bool) {
        match self {
            Self::Text(text)
            | Self::Typed(text)
            | Self::CarryOn(text)
            | Self::Request { text, .. } => (text, None, true),
            Self::Task(dispatch) => (dispatch.task.prompt, None, false),
            Self::Compact(_) => (perihelion_engine::COMPACT_COMMAND.into(), None, false),
            Self::Composer(draft) => (draft.prompt(), Some(draft), true),
            Self::Queued(draft, _) => (draft.prompt(), Some(draft), false),
        }
    }
}

/// What of a draft may cross a restart, its files aside: editable text, the
/// quote, the review comments and the chips without quoted text. Quoted chat excerpts and
/// send intent stay in RAM.
pub(super) fn saved_form(id: &ThreadId, draft: &ComposerDraft) -> SavedComposerDraft {
    let json = |comments: &[ReviewComment]| {
        comments
            .iter()
            .filter_map(|comment| serde_json::to_value(comment).ok())
            .collect()
    };
    SavedComposerDraft {
        text: draft.text.clone(),
        reply: draft
            .reply
            .as_ref()
            .filter(|reply| &reply.thread == id)
            .map(|reply| reply.source.clone()),
        comments: json(&draft.comments),
        comment_boxes: json(&draft.boxes),
        files: Vec::new(),
        references: draft
            .references
            .iter()
            .filter(|reference| reference.is_pointer())
            .filter_map(|reference| serde_json::to_value(reference).ok())
            .collect(),
    }
}

pub(super) fn revive_draft(
    id: &ThreadId,
    saved: SavedComposerDraft,
    items: &[Item],
) -> ComposerDraft {
    // The current thread history, not the saved snapshot, authorizes a quote.
    let reply = saved.reply.and_then(|source| {
        let ix = source.resolve(id, items)?;
        let current = ReplyContext::from_source(&items[ix])?;
        (source == current).then(|| reply::ReplyDraft {
            thread: id.clone(),
            source: current,
        })
    });
    let comments = |saved: Vec<serde_json::Value>| {
        saved
            .into_iter()
            .filter_map(|value| {
                serde_json::from_value(value)
                    .inspect_err(|_| log::warn!("couldn't read a saved review comment"))
                    .ok()
            })
            .collect()
    };
    ComposerDraft {
        text: saved.text,
        reply,
        references: saved
            .references
            .into_iter()
            .filter_map(|value| {
                serde_json::from_value(value)
                    .inspect_err(|_| log::warn!("couldn't read a saved reference"))
                    .ok()
            })
            .collect(),
        comments: comments(saved.comments),
        boxes: comments(saved.comment_boxes),
        ..ComposerDraft::default()
    }
}

impl Workspace {
    /// Save after idle typing instead of touching SQLite on each keystroke.
    /// Switching chats, closing, and clearing flush immediately.
    pub(super) fn schedule_composer_draft_save(&mut self, cx: &mut Context<Self>) {
        if !self.settings.recover_composer_drafts || self.open.is_none() {
            return;
        }
        self._persist_draft = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DRAFT_SAVE_DELAY).await;
            let _ = this.update(cx, |this, cx| this.persist_current_composer_draft(cx));
        });
    }

    pub(super) fn flush_composer_draft(&mut self, cx: &App) {
        self._persist_draft = gpui_kit::Task::ready(());
        self.persist_current_composer_draft(cx);
    }

    fn persist_current_composer_draft(&self, cx: &App) {
        if !self.settings.recover_composer_drafts {
            return;
        }
        let Some(open) = &self.open else { return };
        self.persist_composer_draft(&open.thread.id, &self.current_draft(cx));
    }

    /// Returns false when what should be kept was not.
    pub(super) fn persist_composer_draft(&self, id: &ThreadId, draft: &ComposerDraft) -> bool {
        if !self.settings.recover_composer_drafts {
            return true;
        }
        // The message on its way is the one kept until the agent has it.
        if self.sending_draft.contains(id) {
            return false;
        }
        let draft = self.saved_with_files(id, draft);
        let saved = self.engine.save_composer_draft(id, &draft);
        if saved.is_err() {
            // Do not put draft text, quoted text or other user data in logs.
            log::warn!("couldn't save the local composer draft");
        }
        saved.is_ok()
    }

    /// Where the files of `id`'s message are named from.
    pub(super) fn draft_workdir(&self, id: &ThreadId) -> Option<PathBuf> {
        if let Some(open) = self.open.as_ref().filter(|open| &open.thread.id == id) {
            return Some(open.workdir.clone());
        }
        let thread = self.engine.store().get_thread(id).ok()??;
        self.engine.workdir(&thread).ok()
    }

    /// Whether an attached file may be cleared away: a paste, a temporary file
    /// or a screenshot.
    pub(super) fn may_not_last(&self, path: &std::path::Path, workdir: &std::path::Path) -> bool {
        let temp = std::env::temp_dir();
        !path.starts_with(workdir)
            && (path.starts_with(&temp)
                || temp.canonicalize().is_ok_and(|temp| path.starts_with(temp))
                || path.starts_with(self.data_dir.join("screenshots")))
    }

    fn saved_with_files(&self, id: &ThreadId, draft: &ComposerDraft) -> SavedComposerDraft {
        let mut saved = saved_form(id, draft);
        if !draft.files.is_empty()
            && let Some(workdir) = self.draft_workdir(id)
        {
            saved.files = draft
                .files
                .iter()
                .map(|file| {
                    let path = workdir.join(file);
                    let fleeting = self.may_not_last(&path, &workdir);
                    let mut saved = self.engine.draft_file(path, fleeting);
                    saved.snap = (draft.attachment_origins.get(file))
                        .and_then(|origin| serde_json::to_string(origin.snap.as_deref()?).ok());
                    saved
                })
                .collect();
        }
        saved
    }

    /// A saved draft with its files back, those that have gone put back first.
    fn revive_with_files(
        &self,
        id: &ThreadId,
        mut saved: SavedComposerDraft,
        items: &[Item],
    ) -> ComposerDraft {
        if self.engine.restore_draft_files(&saved).is_err() {
            log::warn!("couldn't put back a file of the local composer draft");
        }
        let files = std::mem::take(&mut saved.files);
        let mut draft = revive_draft(id, saved, items);
        if let Some(workdir) = self.draft_workdir(id) {
            let pasted = crate::attachment_preview::pasted_root();
            // One gone with no copy of it can't come back.
            for file in files
                .iter()
                .filter(|file| file.copy.is_some() || file.path.exists())
            {
                composer_attachments::add_attachment(
                    &mut draft.files,
                    &mut draft.attachment_origins,
                    &file.path,
                    &workdir,
                    file.path.starts_with(&pasted),
                );
                composer_attachments::set_source(
                    &mut draft.attachment_origins,
                    &file.path,
                    &workdir,
                    file.snap.as_deref(),
                );
            }
        }
        draft
    }

    pub(super) fn restore_composer_draft(&self, id: &ThreadId, items: &[Item]) -> ComposerDraft {
        // A message on its way is still on disk: showing it could send it twice.
        if !self.settings.recover_composer_drafts || self.sending_draft.contains(id) {
            return ComposerDraft::default();
        }
        let saved = match self.engine.store().saved_composer_draft(id) {
            Ok(Some(saved)) => saved,
            Ok(None) => return ComposerDraft::default(),
            Err(_) => {
                log::warn!("couldn't read the local composer draft");
                return ComposerDraft::default();
            }
        };
        self.revive_with_files(id, saved, items)
    }

    /// Takes back the drafts an earlier run kept, so that the sidebar shows
    /// which chats have one.
    pub(super) fn load_saved_drafts(&mut self) {
        if !self.settings.recover_composer_drafts {
            return;
        }
        let store = self.engine.store().clone();
        for id in store.threads_with_drafts().unwrap_or_default() {
            let saved = store.saved_composer_draft(&id).unwrap_or_default();
            let spares = store.spare_composer_drafts(&id).unwrap_or_default();
            // Only a quote is checked against the chat it is from.
            let quotes = saved
                .iter()
                .chain(&spares)
                .any(|saved| saved.reply.is_some());
            let items = if quotes {
                store.list_items(&id).unwrap_or_default()
            } else {
                Vec::new()
            };
            self.load_spare_drafts(&id, &items);
            let Some(saved) = saved else { continue };
            let draft = self.revive_with_files(&id, saved, &items);
            if !draft.is_empty() {
                self.drafts.insert(id, draft);
            }
        }
    }

    pub(super) fn persist_spare_drafts(&self, id: &ThreadId) {
        if !self.settings.recover_composer_drafts {
            return;
        }
        let drafts: Vec<_> = self
            .spare_drafts
            .get(id)
            .into_iter()
            .flatten()
            .map(|draft| self.saved_with_files(id, draft))
            .filter(|draft| *draft != SavedComposerDraft::default())
            .collect();
        if self.engine.save_spare_composer_drafts(id, &drafts).is_err() {
            log::warn!("couldn't save the local composer draft");
        }
    }

    /// Takes back the spare drafts an earlier run kept for a chat.
    pub(super) fn load_spare_drafts(&mut self, id: &ThreadId, items: &[Item]) {
        if !self.settings.recover_composer_drafts || self.spare_drafts.contains_key(id) {
            return;
        }
        match self.engine.store().spare_composer_drafts(id) {
            Ok(saved) if !saved.is_empty() => {
                let drafts = saved
                    .into_iter()
                    .map(|saved| self.revive_with_files(id, saved, items))
                    .collect();
                self.spare_drafts.insert(id.clone(), drafts);
            }
            Ok(_) => {}
            Err(_) => log::warn!("couldn't read the local composer draft"),
        }
    }

    pub(super) fn composer_has_draft(&self, cx: &App) -> bool {
        self.composer.read(cx).text().chars().next().is_some()
            || !self.attached_files.is_empty()
            || !self.attached_references.is_empty()
            || self.reply_draft.is_some()
            || !self.review_comments.read(cx).is_empty()
    }

    pub(super) fn current_draft(&self, cx: &App) -> ComposerDraft {
        ComposerDraft {
            text: self.composer.read(cx).value().to_string(),
            files: self.attached_files.clone(),
            attachment_origins: self.attachment_origins.clone(),
            references: self.attached_references.clone(),
            comments: self.review_comments.read(cx).clone(),
            boxes: [&self.diff_box, &self.file_box]
                .into_iter()
                .filter_map(|comment_box| comment_box.read(cx).draft(cx))
                .collect(),
            reply: self.reply_draft.clone().filter(|reply| {
                self.open
                    .as_ref()
                    .is_some_and(|open| open.thread.id == reply.thread)
            }),
        }
    }

    pub(super) fn clear_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.attached_files.clear();
        self.attachment_origins.clear();
        self.attached_references.clear();
        self.reply_draft = None;
        self.review_comments.update(cx, |list, cx| {
            list.clear();
            cx.notify();
        });
        self.reference_picker = None;
        self.suggestion_menu.reset();
        self.composer
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.flush_composer_draft(cx);
        cx.notify();
    }

    /// No window update is necessary: the caller immediately replaces the editor
    /// or closes the last chat.
    pub(super) fn park_open_draft(&mut self, cx: &mut Context<Self>) {
        // Leaving a chat releases the microphone.
        self.leave_dictation(cx);
        self.stop_reading(cx);
        self.flush_composer_draft(cx);
        let comments = self.review_comments.update(cx, |list, cx| {
            cx.notify();
            std::mem::take(list)
        });
        let boxes = [&self.diff_box, &self.file_box]
            .into_iter()
            .filter_map(|comment_box| {
                let draft = comment_box.read(cx).draft(cx);
                comment_box.update(cx, |comment_box, cx| comment_box.cancel(cx));
                draft
            })
            .collect();
        let Some(open) = &self.open else { return };
        let draft = ComposerDraft {
            text: self.composer.read(cx).value().to_string(),
            files: std::mem::take(&mut self.attached_files),
            attachment_origins: std::mem::take(&mut self.attachment_origins),
            references: std::mem::take(&mut self.attached_references),
            reply: self
                .reply_draft
                .take()
                .filter(|reply| reply.thread == open.thread.id),
            comments,
            boxes,
        };
        if !draft.is_empty() {
            self.drafts.insert(open.thread.id.clone(), draft);
        }
    }

    /// The parked draft of a chat that is not on screen, what an earlier run
    /// kept included, so writing to it loses nothing.
    pub(super) fn parked_draft(&mut self, id: &ThreadId) -> &mut ComposerDraft {
        if !self.drafts.contains_key(id) {
            let items = self.engine.store().list_items(id).unwrap_or_default();
            self.load_spare_drafts(id, &items);
            let kept = self.restore_composer_draft(id, &items);
            self.drafts.insert(id.clone(), kept);
        }
        self.drafts.entry(id.clone()).or_default()
    }

    pub(super) fn recover_draft(
        &mut self,
        id: &ThreadId,
        draft: ComposerDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // What this chat holds now moves to the next draft; a message that
        // failed stays behind.
        if self.creating && self.moving_draft.as_ref() == Some(id) {
            self.spare_drafts
                .entry(id.clone())
                .or_default()
                .push_back(draft);
            self.persist_spare_drafts(id);
            cx.notify();
            return;
        }
        if self.open.as_ref().is_some_and(|open| &open.thread.id == id) {
            if self.current_draft(cx).is_empty() {
                self.apply_composer_draft(draft, false, window, cx);
                cx.notify();
                return;
            }
        } else {
            // What an earlier run kept for this chat comes first, so it is not
            // written over.
            let items = self.engine.store().list_items(id).unwrap_or_default();
            self.load_spare_drafts(id, &items);
            if !self.drafts.contains_key(id) {
                let kept = self.restore_composer_draft(id, &items);
                if !kept.is_empty() {
                    self.drafts.insert(id.clone(), kept);
                }
            }
            if let std::collections::hash_map::Entry::Vacant(entry) = self.drafts.entry(id.clone())
            {
                let saved = draft.clone();
                entry.insert(draft);
                self.persist_composer_draft(id, &saved);
                return;
            }
        }
        self.spare_drafts
            .entry(id.clone())
            .or_default()
            .push_back(draft);
        self.persist_spare_drafts(id);
        cx.notify();
    }

    /// Drops the unsent message of a chat.
    pub(super) fn discard_draft(
        &mut self,
        id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.discard_dictation(id);
        let on_screen = self.open.as_ref().is_some_and(|open| &open.thread.id == id);
        let draft = if on_screen {
            let mut draft = self.current_draft(cx);
            // Comments still being typed stay in their boxes.
            draft.boxes.clear();
            self.clear_composer(window, cx);
            self.opened_draft = None;
            draft
        } else {
            let draft = self.drafts.remove(id);
            let draft = draft.filter(|draft| draft.label().is_some());
            self.persist_composer_draft(id, &ComposerDraft::default());
            // Without one the row shows the first of those kept beside it.
            draft
                .or_else(|| self.take_spare_draft(id))
                .unwrap_or_default()
        };
        if draft.is_empty() {
            return;
        }
        let revert = undo::Revert::Draft(id.clone(), Box::new(draft));
        self.offer_undo("Discarded", revert, cx);
    }

    fn take_spare_draft(&mut self, id: &ThreadId) -> Option<ComposerDraft> {
        let drafts = self.spare_drafts.get_mut(id)?;
        let draft = drafts.pop_front();
        if drafts.is_empty() {
            self.spare_drafts.remove(id);
        }
        self.persist_spare_drafts(id);
        draft
    }

    /// An explicit swap keeps both the unsent message and any newer editor
    /// contents as independent drafts. Nothing is concatenated or sent.
    fn swap_draft(&mut self, id: &ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.as_ref().is_none_or(|open| &open.thread.id != id) {
            return;
        }
        let current = self.current_draft(cx);
        let Some(drafts) = self.spare_drafts.get_mut(id) else {
            return;
        };
        let Some(next) = drafts.front().cloned() else {
            return;
        };
        if !current.is_empty() {
            drafts.push_back(current);
        }
        // A row names a draft's files before the other one lets go of them.
        self.persist_spare_drafts(id);
        self.apply_composer_draft(next, true, window, cx);
        self.take_spare_draft(id);
        cx.notify();
    }

    /// Restores one whole draft rather than mixing it with the current editor.
    pub(super) fn apply_composer_draft(
        &mut self,
        draft: ComposerDraft,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attached_files = draft.files;
        self.attachment_origins = draft.attachment_origins;
        self.attached_references = draft.references;
        self.drop_unusable_references(cx);
        self.reply_draft = draft.reply.filter(|reply| {
            self.open
                .as_ref()
                .is_some_and(|open| open.thread.id == reply.thread)
        });
        self.review_comments.update(cx, |list, cx| {
            *list = draft.comments;
            cx.notify();
        });
        let (diff, file): (Vec<_>, Vec<_>) =
            draft.boxes.into_iter().partition(|c| c.side.is_some());
        for (comment_box, open) in [(&self.diff_box, diff), (&self.file_box, file)] {
            comment_box.update(cx, |comment_box, cx| {
                comment_box.set_draft(open.into_iter().next(), window, cx)
            });
        }
        self.reference_picker = None;
        self.suggestion_menu.reset();
        self.composer.update(cx, |editor, cx| {
            editor.set_value(draft.text, window, cx);
            if focus {
                editor.focus(window, cx);
            }
        });
        self.flush_composer_draft(cx);
    }

    pub(super) fn render_spare_draft(
        &self,
        id: &ThreadId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let next = self.spare_drafts.get(id)?.front()?;
        let text = cite::written_out(&next.text, &next.references);
        let preview = text
            .lines()
            .find(|s| !s.trim().is_empty())
            .map(str::trim)
            .or_else(|| next.files.first().map(String::as_str))
            .or_else(|| {
                next.references
                    .first()
                    .map(references::ChatReference::title)
            })
            .unwrap_or("");
        let id = id.clone();
        Some(h_flex().gap_2().px_3().py_1().min_w_0().text_xs()
            .child(div().flex_1().min_w_0().truncate().child(format!("Saved draft: {preview}")))
            .child(Button::new("restore-unsent-draft").outline().small().label("Open draft")
                .tooltip("Open this draft without sending. Your current text and files are kept.")
                .on_click(cx.listener(move |this, _, window, cx| this.swap_draft(&id, window, cx))))
            .into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_perihelion_or_an_agent_wrote_is_never_typed() {
        assert!(!TurnMessage::from("/deploy".to_owned()).is_typed());
        assert!(TurnMessage::Typed("/deploy".into()).is_typed());
        assert!(TurnMessage::Composer(ComposerDraft::default()).is_typed());
    }
    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn unsent_text_and_reply_survive_reopen_without_attachments_or_send(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let first_engine = Engine::open(data.path()).unwrap();
        assert!(!first_engine.settings().unwrap().recover_composer_drafts);
        let settings = AppSettings {
            recover_composer_drafts: true,
            ..first_engine.settings().unwrap()
        };
        first_engine.save_settings(&settings).unwrap();
        let project = first_engine.add_project(project_dir.path()).unwrap();
        let [a, b] = ["A", "B"].map(|name| {
            first_engine
                .create_thread(&project.id, name, Isolation::ProjectRoot)
                .unwrap()
                .id
        });
        let source = Item {
            id: ItemId::generate(),
            thread_id: a.clone(),
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            kind: ItemKind::AssistantMessage,
            text: "Only A has this answer".into(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 123,
        };
        first_engine.store().insert_item(&source).unwrap();
        cache_agents_for_test(&first_engine);
        cx.update(gpui_kit::init);
        let mut view = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(first_engine.clone(), data.path().into(), window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        let quoted = ReplyContext::from_source(&source).unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |ws, cx| ws.open_thread(&a, window, cx));
            window.render_frame(app);
            window.click(
                SharedString::from(format!("reply-action-{}", source.id)),
                app,
            );
            window.input("  Draft for A", app);
            view.update(app, |ws, cx| {
                let workdir = ws.open.as_ref().unwrap().workdir.clone();
                let picked = workdir.join("active-attachment.txt");
                composer_attachments::add_attachment(
                    &mut ws.attached_files,
                    &mut ws.attachment_origins,
                    &picked,
                    &workdir,
                    false,
                );
                assert!(ws.attachment_origins.contains_key("active-attachment.txt"));
                assert_eq!(ws.current_draft(cx).reply.unwrap().source, quoted);
                ws.open_thread(&b, window, cx);
            });
            view.update(app, |ws, cx| {
                ws.open_thread(&a, window, cx);
            });
            // Seed a deliberately invalid cross-thread quote only while B is
            // closed, so a live empty editor cannot replace the fixture.
            first_engine
                .store()
                .save_composer_draft(
                    &b,
                    &SavedComposerDraft {
                        text: "Draft for B".into(),
                        reply: Some(quoted.clone()),
                        ..SavedComposerDraft::default()
                    },
                )
                .unwrap();
            // Type in A and close while saving is still debounced.
            window.render_frame(app);
            view.update(app, |ws, cx| {
                ws.composer.update(cx, |editor, cx| {
                    let end = editor.value().len();
                    editor.set_selected_range(end..end, cx);
                });
            });
            window.input(" Still A", app);
            view.update(app, |ws, _| {
                // A follow-up which was queued before shutdown is not a draft.
                ws.queue
                    .push(b.clone(), "Do not resume this queued turn".into());
                assert!(ws.queue.has(&b));
            });
        })
        .unwrap();
        let dropped = view.downgrade();
        drop(view);
        cx.update_window(frame.into(), |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        cx.update(|_| assert!(dropped.upgrade().is_none(), "old workspace must be closed"));
        drop(first_engine);

        let engine = Engine::open(data.path()).unwrap();
        let mut view = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |ws, cx| {
                ws.open_thread(&a, window, cx);
                let restored = ws.current_draft(cx);
                assert!(restored.text.contains("  Draft for A"));
                assert!(restored.text.contains("Still A"));
                assert_eq!(restored.reply.unwrap().source, quoted);
                assert!(restored.files.is_empty());
                assert!(restored.attachment_origins.is_empty());
                assert!(restored.references.is_empty());
                assert!(!ws.queue.has(&a));
                ws.clear_composer(window, cx);
                assert!(engine.store().saved_composer_draft(&a).unwrap().is_none());
                ws.open_thread(&b, window, cx);
                let other = ws.current_draft(cx);
                assert_eq!(other.text, "Draft for B");
                assert!(
                    other.reply.is_none(),
                    "a different thread cannot authorize the quote"
                );
                assert!(!ws.queue.has(&b));
            });
        })
        .unwrap();
        assert!(engine.store().list_runs(&a).unwrap().is_empty());
        assert!(engine.store().list_runs(&b).unwrap().is_empty());
    }

    #[gpui_kit::test]
    fn swapping_drafts_keeps_the_only_copy_of_a_file(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) =
            super::super::shortcuts::tests::window_with_chats(cx, &["One"]);
        let temp = tempfile::tempdir().unwrap();
        let [a, b] = ["a.txt", "b.txt"].map(|name| {
            let path = temp.path().join(name);
            std::fs::write(&path, name).unwrap();
            path.to_string_lossy().into_owned()
        });
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.settings.recover_composer_drafts = true;
                view.engine
                    .update_settings(|s| s.recover_composer_drafts = true)
                    .unwrap();
                view.open_thread(&ids[0], w, cx);
                let spare = ComposerDraft {
                    files: vec![b.clone()],
                    ..Default::default()
                };
                view.spare_drafts
                    .entry(ids[0].clone())
                    .or_default()
                    .push_back(spare);
                view.persist_spare_drafts(&ids[0]);
                view.attached_files = vec![a.clone()];
                view.flush_composer_draft(cx);
                // Both are gone from where they were.
                std::fs::remove_file(&a).unwrap();
                std::fs::remove_file(&b).unwrap();
                view.swap_draft(&ids[0], w, cx);
                let spares = view.engine.store().spare_composer_drafts(&ids[0]).unwrap();
                view.engine.restore_draft_files(&spares[0]).unwrap();
                assert_eq!(std::fs::read_to_string(&a).unwrap(), "a.txt");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn picker_and_failed_send_follow_their_chat(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(project_dir.path()).unwrap();
        let [a, b] = ["First", "Second"].map(|name| {
            engine
                .create_thread(&project.id, name, Isolation::ProjectRoot)
                .unwrap()
                .id
        });
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut ws = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            ws = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let ws = ws.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            ws.update(app, |this, cx| this.open_thread(&a, window, cx));
            window.click("attach", app);
            ws.update(app, |this, cx| this.open_thread(&b, window, cx));
            window.input("Only in B", app);
        })
        .unwrap();
        assert!(cx.did_prompt_for_paths());
        let selected = project_dir.path().canonicalize().unwrap().join("first.txt");
        cx.simulate_path_prompt_response(|_| Some(vec![selected.clone(), selected]));
        cx.run_until_parked();
        let mut origin_before_send = Default::default();
        cx.update_window(frame.into(), |_, window, app| {
            ws.update(app, |this, cx| {
                assert_eq!(
                    this.current_draft(cx),
                    ComposerDraft {
                        text: "Only in B".into(),
                        files: vec![],
                        references: Vec::new(),
                        reply: None,
                        ..ComposerDraft::default()
                    }
                );
                this.open_thread(&a, window, cx);
                assert_eq!(
                    this.current_draft(cx),
                    ComposerDraft {
                        text: "".into(),
                        files: vec!["first.txt".into()],
                        attachment_origins: this.attachment_origins.clone(),
                        ..ComposerDraft::default()
                    }
                );
                assert!(this.attachment_origins.contains_key("first.txt"));
                origin_before_send = this.attachment_origins.clone();
                // The picker is independent of agent availability. To exercise a
                // real asynchronous send failure, make the selected binary absent.
                let choice = &mut this.agents[this.agent_ix];
                choice.available = true;
                choice.needs_account = false;
                choice.launch.program = data
                    .path()
                    .join("agent-does-not-exist")
                    .to_string_lossy()
                    .into();
            });
            window.input("  first send  ", app);
            window.click("send", app);
            // Same UI update: the planner has not delivered its result yet.
            ws.update(app, |this, cx| {
                assert!(this.preparing.contains(&a));
                this.composer
                    .update(cx, |s, cx| s.set_value("next draft", window, cx));
                this.attached_files.push("next.txt".into());
                this.open_thread(&b, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            ws.update(app, |this, cx| {
                assert!(!this.preparing.contains(&a));
                assert_eq!(this.current_draft(cx).text, "Only in B");
                assert!(this.attached_files.is_empty());
                assert!(!this.spare_drafts.contains_key(&b));
                this.open_thread(&a, window, cx);
                assert_eq!(this.current_draft(cx).text, "next draft");
                assert_eq!(this.attached_files, ["next.txt"]);
            });
            window.click("restore-unsent-draft", app);
            assert_eq!(
                ws.read(app).current_draft(app),
                ComposerDraft {
                    text: "  first send  ".into(),
                    files: vec!["first.txt".into()],
                    attachment_origins: origin_before_send,
                    ..ComposerDraft::default()
                }
            );
            window.click("restore-unsent-draft", app);
            assert_eq!(
                ws.read(app).current_draft(app),
                ComposerDraft {
                    text: "next draft".into(),
                    files: vec!["next.txt".into()],
                    ..ComposerDraft::default()
                }
            );
            assert!(!ws.read(app).queue.has(&a));
        })
        .unwrap();
    }
}
