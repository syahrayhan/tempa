//! The editor holds one visible draft; navigation parks its text and attachments
//! together. A failed submission is editable input, never another queued send.

use super::*;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ComposerDraft {
    pub(super) text: String,
    pub(super) files: Vec<String>,
    pub(super) attachment_origins: composer_attachments::AttachmentOrigins,
    pub(super) references: Vec<references::ChatReference>,
    pub(super) reply: Option<reply::ReplyDraft>,
}

impl ComposerDraft {
    pub(super) fn is_empty(&self) -> bool {
        self.text.is_empty()
            && self.files.is_empty()
            && self.references.is_empty()
            && self.reply.is_none()
    }

    pub(super) fn prompt(&self) -> String {
        references::with_references(
            with_attachments(self.text.trim(), &self.files),
            &self.references,
        )
    }
}

/// Generated instructions already have their final text. A submission from the
/// editor also carries the original whitespace and removable attachment chips.
pub(super) enum TurnMessage {
    Text(String),
    Composer(ComposerDraft),
    /// The user decided to send earlier, but automatic dispatch is not a fresh
    /// scroll gesture and must not move a reader who has since navigated.
    Queued(ComposerDraft),
}

impl From<String> for TurnMessage {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl TurnMessage {
    pub(super) fn into_parts(self) -> (String, Option<ComposerDraft>, bool) {
        match self {
            Self::Text(text) => (text, None, true),
            Self::Composer(draft) => (draft.prompt(), Some(draft), true),
            Self::Queued(draft) => (draft.prompt(), Some(draft), false),
        }
    }
}

impl Workspace {
    pub(super) fn composer_has_draft(&self, cx: &App) -> bool {
        self.composer.read(cx).text().chars().next().is_some()
            || !self.attached_files.is_empty()
            || !self.attached_references.is_empty()
            || self.reply_draft.is_some()
    }

    pub(super) fn current_draft(&self, cx: &App) -> ComposerDraft {
        ComposerDraft {
            text: self.composer.read(cx).value().to_string(),
            files: self.attached_files.clone(),
            attachment_origins: self.attachment_origins.clone(),
            references: self.attached_references.clone(),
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
        self.reference_picker = None;
        self.composer
            .update(cx, |state, cx| state.set_value("", window, cx));
        cx.notify();
    }

    /// No window update is necessary: the caller immediately replaces the editor
    /// or closes the last chat.
    pub(super) fn park_open_draft(&mut self, cx: &App) {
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
        };
        if !draft.is_empty() {
            self.drafts.insert(open.thread.id.clone(), draft);
        }
    }

    pub(super) fn recover_draft(
        &mut self,
        id: &ThreadId,
        draft: ComposerDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open.as_ref().is_some_and(|open| &open.thread.id == id) {
            if self.current_draft(cx).is_empty() {
                self.apply_composer_draft(draft, false, window, cx);
                cx.notify();
                return;
            }
        } else if let std::collections::hash_map::Entry::Vacant(entry) =
            self.drafts.entry(id.clone())
        {
            entry.insert(draft);
            return;
        }
        self.spare_drafts
            .entry(id.clone())
            .or_default()
            .push_back(draft);
        cx.notify();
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
        let Some(next) = drafts.pop_front() else {
            return;
        };
        if !current.is_empty() {
            drafts.push_back(current);
        }
        if drafts.is_empty() {
            self.spare_drafts.remove(id);
        }
        self.apply_composer_draft(next, true, window, cx);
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
        self.reply_draft = draft.reply.filter(|reply| {
            self.open
                .as_ref()
                .is_some_and(|open| open.thread.id == reply.thread)
        });
        self.reference_picker = None;
        self.composer.update(cx, |editor, cx| {
            editor.set_value(draft.text, window, cx);
            if focus {
                editor.focus(window, cx);
            }
        });
    }

    pub(super) fn render_spare_draft(
        &self,
        id: &ThreadId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let next = self.spare_drafts.get(id)?.front()?;
        let preview = next
            .text
            .lines()
            .find(|s| !s.trim().is_empty())
            .map(str::trim)
            .or_else(|| next.files.first().map(String::as_str))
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
    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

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
