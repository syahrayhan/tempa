//! The questions agents wait on: their cards, sending the answer, and what
//! becomes of typed words when a question goes away unanswered.

use perihelion_acp::{AcpError, Answers};
use perihelion_engine::{AnswerFiles, PendingQuestion, QuestionOutcome, answers_with_files};

use super::question_card::{CardEvent, QuestionCard};
use super::*;

/// Which agent asked.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Asker {
    /// A chat's turn: its key in `live` and that process.
    Turn(String, u64),
    /// A chat's side agent.
    Side(ThreadId),
}

/// A question with its card.
pub(super) struct Card {
    pub(super) asker: Asker,
    pub(super) request: String,
    pub(super) view: Entity<QuestionCard>,
    _events: Subscription,
}

impl Workspace {
    pub(super) fn new_card(
        &mut self,
        asker: Asker,
        thread: &ThreadId,
        question: PendingQuestion,
        cx: &mut Context<Self>,
    ) -> Card {
        // Only the chat on screen may move the focus to its card, and only from
        // the input the card stands in for.
        let composer = (self.open.as_ref())
            .is_some_and(|open| open.thread.id == *thread)
            .then(|| match &asker {
                Asker::Turn(..) => self.composer.focus_handle(cx),
                Asker::Side(_) => self.side_chat_input.focus_handle(cx),
            });
        let resize = self.settings.resize_image_attachments;
        let (message, elicitation) = (question.message, question.elicitation);
        let view = cx.new(|cx| QuestionCard::new(message, elicitation, composer, resize, cx));
        let request = question.request_id;
        let events = {
            let (asker, request) = (asker.clone(), request.clone());
            cx.subscribe(&view, move |this, _, event: &CardEvent, cx| {
                let reply = match event {
                    CardEvent::Send(answers, files) => Some((answers.clone(), files.clone())),
                    CardEvent::Dismiss => None,
                };
                this.answer_question(&asker, &request, reply, cx);
            })
        };
        Card {
            asker,
            request,
            view,
            _events: events,
        }
    }

    /// Brings the cards of the turn under `key` in line with its questions.
    /// Returns the chat when the agent has asked something new.
    pub(super) fn sync_questions(&mut self, key: &str, cx: &mut Context<Self>) -> Option<ThreadId> {
        let live = self.live.get(key)?;
        let asker = Asker::Turn(key.to_owned(), live.generation);
        let thread = live.thread_id.clone();
        let open: Vec<PendingQuestion> = live
            .recorder
            .as_ref()
            .map(|recorder| recorder.questions().cloned().collect())
            .unwrap_or_default();
        let (kept, gone): (Vec<Card>, Vec<Card>) = std::mem::take(&mut self.cards)
            .into_iter()
            .partition(|card| {
                !matches!(&card.asker, Asker::Turn(other, _) if other == key)
                    || card.asker == asker && open.iter().any(|q| q.request_id == card.request)
            });
        self.cards = kept;
        // However a question went away, the agent gets a reply. One already
        // answered is unknown to the connection, so this sends nothing.
        for card in gone.iter().filter(|card| card.asker == asker) {
            let _ = live.connection.respond_question(&card.request, None);
        }
        self.keep_drafts(&thread, &gone, cx);
        let mut asked = None;
        for question in open {
            let known = self
                .cards
                .iter()
                .any(|card| card.asker == asker && card.request == question.request_id);
            if !known {
                let card = self.new_card(asker.clone(), &thread, question, cx);
                self.cards.push(card);
                asked = Some(thread.clone());
            }
        }
        asked
    }

    /// The agent says a link's flow is finished. That accepts it only when the
    /// user went there; otherwise it is turned down as not answered.
    pub(super) fn link_completed(&mut self, asker: &Asker, request: &str, cx: &mut Context<Self>) {
        let Some(card) = self.card(asker, request) else {
            return;
        };
        let opened = card.read(cx).opened();
        if !opened {
            card.update(cx, |card, _| card.ended_by_agent = true);
        }
        self.answer_question(asker, request, opened.then(Default::default), cx);
    }

    /// Words typed into questions that went away move to the chat's draft.
    pub(super) fn keep_drafts(&mut self, thread: &ThreadId, gone: &[Card], cx: &mut Context<Self>) {
        let typed: Vec<String> = gone
            .iter()
            .flat_map(|card| card.view.read(cx).drafts())
            .collect();
        let files: Vec<String> = gone
            .iter()
            .flat_map(|card| card.view.read(cx).attached())
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        if !typed.is_empty() || !files.is_empty() {
            let draft = drafts::ComposerDraft {
                text: typed.join("\n\n"),
                files,
                ..Default::default()
            };
            self.recover_draft_later(thread.clone(), draft, cx);
        }
    }

    /// The card to show for `thread`'s turn: the oldest question first.
    pub(super) fn question_card_of(&self, thread: &ThreadId) -> Option<Entity<QuestionCard>> {
        self.cards
            .iter()
            .find(|card| match &card.asker {
                Asker::Turn(key, generation) => self.live.get(key).is_some_and(|live| {
                    live.thread_id == *thread && live.generation == *generation
                }),
                Asker::Side(_) => false,
            })
            .map(|card| card.view.clone())
    }

    /// Files dropped on a chat that waits on a question go to its card, never
    /// into the composer's draft, which is out of sight. Says whether it did.
    pub(super) fn drop_on_question(
        &self,
        thread: &ThreadId,
        paths: &gpui_kit::ExternalPaths,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(card) = self.question_card_of(thread) else {
            return false;
        };
        card.update(cx, |card, cx| card.drop_files(paths.paths().to_vec(), cx));
        true
    }

    /// The card under a pane that only follows its chat.
    pub(super) fn pane_question(&self, thread: &ThreadId) -> Option<impl IntoElement> {
        self.question_card_of(thread)
            .map(|card| div().flex_none().p_2().child(card))
    }

    /// The card in the composer's place, with the turn's Stop beside it.
    pub(super) fn render_question_composer(
        &self,
        open: &OpenThread,
        card: Entity<QuestionCard>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .w_full()
            .min_w_0()
            .gap_1()
            .child(card)
            .when(open.running.is_some(), |this| {
                this.child(
                    h_flex().justify_end().child(
                        Button::new("question-stop")
                            .ghost()
                            .small()
                            .icon(IconName::CircleStop)
                            .label("Stop")
                            .tooltip("Stop the turn that asks")
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                    ),
                )
            })
            .into_any_element()
    }

    /// Sends the answer, or with `None` the dismissal, and records it. Files
    /// are first copied to where the chat keeps them.
    pub(super) fn answer_question(
        &mut self,
        asker: &Asker,
        request: &str,
        reply: Option<(Answers, AnswerFiles)>,
        cx: &mut Context<Self>,
    ) {
        let thread = match asker {
            Asker::Turn(key, _) => self.live.get(key).map(|live| live.thread_id.clone()),
            Asker::Side(thread) => Some(thread.clone()),
        };
        match (reply, thread) {
            (Some((answers, files)), Some(thread)) if !files.is_empty() => {
                let (asker, request) = (asker.clone(), request.to_owned());
                let engine = self.engine.clone();
                cx.spawn(async move |this, cx| {
                    let kept = cx
                        .background_spawn(async move { engine.keep_answer_files(&thread, &files) })
                        .await;
                    let _ = this.update(cx, |this, cx| match kept {
                        Ok(kept) => {
                            this.deliver_answer(&asker, &request, Some((answers, kept)), cx)
                        }
                        Err(error) => this.answer_failed(&asker, &request, &error.to_string(), cx),
                    });
                })
                .detach();
            }
            (reply, _) => self.deliver_answer(asker, request, reply, cx),
        }
    }

    fn answer_failed(&mut self, asker: &Asker, request: &str, error: &str, cx: &mut Context<Self>) {
        self.notice = Some(format!("Couldn't send the answer: {error}").into());
        if let Some(card) = self.card(asker, request) {
            card.update(cx, |card, cx| card.retry(cx));
        }
        cx.notify();
    }

    /// `reply` holds the answers as typed and the files as kept.
    fn deliver_answer(
        &mut self,
        asker: &Asker,
        request: &str,
        reply: Option<(Answers, AnswerFiles)>,
        cx: &mut Context<Self>,
    ) {
        let connection = match asker {
            Asker::Turn(key, generation) => self
                .live
                .get(key)
                .filter(|live| live.generation == *generation)
                .map(|live| live.connection.clone()),
            Asker::Side(thread) => self.side_connection(thread),
        };
        let wire = reply.as_ref().map(|(answers, files)| {
            match self.card(asker, request).filter(|_| !files.is_empty()) {
                Some(card) => answers_with_files(card.read(cx).elicitation(), answers, files),
                None => answers.clone(),
            }
        });
        let sent = match connection {
            Some(connection) => connection.respond_question(request, wire.as_ref()),
            None => Err(AcpError::UnknownQuestion),
        };
        if let Err(error) = sent {
            if let Some((_, files)) = &reply {
                self.engine.drop_answer_files(files);
            }
            return self.answer_failed(asker, request, &error.to_string(), cx);
        }
        let ended_by_agent = self
            .card(asker, request)
            .is_some_and(|card| card.read(cx).ended_by_agent);
        match asker {
            Asker::Turn(key, _) => {
                // Removed first, so its words do not move to the composer.
                self.cards
                    .retain(|card| card.asker != *asker || card.request != request);
                let Some(live) = self.live.get_mut(key) else {
                    return;
                };
                let thread = live.thread_id.clone();
                let Some(recorder) = live.recorder.as_mut() else {
                    return;
                };
                let outcome = match &reply {
                    Some((answers, files)) => QuestionOutcome::Answered { answers, files },
                    None if ended_by_agent => QuestionOutcome::Completed,
                    None => QuestionOutcome::Dismissed,
                };
                let changes = recorder.close_question(request, outcome);
                self.show_changes(&thread, changes);
                self.reload_projects();
            }
            Asker::Side(thread) => {
                let note = if reply.is_some() {
                    "You answered the agent's question."
                } else if ended_by_agent {
                    "The agent finished the link before you opened it."
                } else {
                    "You dismissed the agent's question."
                };
                self.close_side_question(thread, request, note);
            }
        }
        cx.notify();
    }

    fn card(&self, asker: &Asker, request: &str) -> Option<Entity<QuestionCard>> {
        let side = match asker {
            Asker::Side(thread) => self.side_cards(thread),
            Asker::Turn(..) => &self.cards,
        };
        side.iter()
            .find(|card| card.asker == *asker && card.request == request)
            .map(|card| card.view.clone())
    }

    fn show_changes(&mut self, thread: &ThreadId, changes: Vec<perihelion_engine::ItemChange>) {
        for split in self.panes_of(thread) {
            for change in &changes {
                upsert(&mut split.items, change.item.clone());
            }
        }
        if let Some(open) = &mut self.open
            && open.thread.id == *thread
        {
            for change in changes {
                let ix = upsert(&mut open.items, change.item);
                open.transcript.changed(ix);
            }
        }
    }
}
