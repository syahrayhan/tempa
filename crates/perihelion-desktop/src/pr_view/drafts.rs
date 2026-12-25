//! What is typed on a pull request and what of it is being sent. There is one per pull request
//! for the whole app, so two views of it never hold different text or send it twice, and it is
//! saved as it changes.

use std::collections::{HashMap, HashSet};

use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EntityId, EventEmitter, Global, SharedString,
    Subscription, Task, Window,
};
use perihelion_engine::{Engine, PrDrafts};
use perihelion_git::{DraftComment, Posted, ReviewResult, Verdict};

/// A box text is typed in.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Field {
    Comment,
    Summary,
    /// A reply to the thread with this id.
    Reply(String),
}

/// The reader pressed Cmd/Ctrl+Enter in a box.
pub(super) struct Submit(pub Field);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Sending {
    Comment,
    Review,
    Reply(String),
}

/// How far the line comments of older commits got with the diff of the newer one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Check {
    Running,
    /// What could be placed was; the rest is on code that changed.
    Done,
    /// The newer diff could not be read.
    Failed,
}

pub(super) struct Shared {
    key: String,
    engine: Engine,
    pub drafts: PrDrafts,
    /// Why the drafts are not being saved.
    pub save_error: Option<SharedString>,
    /// The saved drafts could not be read, so nothing is written over them.
    unreadable: bool,
    pub verdict: Verdict,
    /// The head commit older line comments were last looked for in, and how that went.
    pub check: Option<(String, Check)>,
    /// Which check that is: what an earlier one found is dropped.
    revision: u64,
    pub sending: Option<Sending>,
    inputs: HashMap<Field, (Entity<TextareaState>, Subscription)>,
    /// Threads whose reply box is open.
    pub replying: HashSet<String>,
    /// Why a reply to a thread did not go through.
    pub reply_errors: HashMap<String, SharedString>,
    /// The view that drew a box last: the only one Cmd/Ctrl+Enter is meant for.
    pub owner: Option<EntityId>,
    /// Files marked viewed, with how their diff read then.
    pub viewed: HashMap<String, u64>,
    save: Task<()>,
    /// Writes asked for that have not landed.
    writing: usize,
}

impl EventEmitter<Submit> for Shared {}

#[derive(Default)]
struct Registry(HashMap<String, Entity<Shared>>);

impl Global for Registry {}

/// Whether the key being handled is an auto-repeat of one that is held down.
#[derive(Default)]
struct KeyHeld(bool);

impl Global for KeyHeld {}

/// Told by the column before the box it was pressed in reports it.
pub(super) fn set_key_held(held: bool, cx: &mut App) {
    cx.set_global(KeyHeld(held));
}

/// A held Cmd/Ctrl+Enter must not count as a second press, or send anything twice.
pub(super) fn key_held(cx: &App) -> bool {
    cx.try_global::<KeyHeld>().is_some_and(|held| held.0)
}

/// The shared state under `key`, read from the store the first time.
pub(super) fn shared(key: &str, engine: &Engine, cx: &mut App) -> Entity<Shared> {
    if let Some(found) = cx.default_global::<Registry>().0.get(key) {
        return found.clone();
    }
    let (drafts, error) = match engine.pr_drafts(key) {
        Ok(drafts) => (drafts, None),
        Err(error) => {
            log::warn!("could not read the drafts of {key}: {error}");
            let note = "The saved draft could not be read. It is left as it is, and what you \
                        type now is not saved.";
            (PrDrafts::default(), Some(note))
        }
    };
    let entity = cx.new(|_| Shared {
        key: key.to_string(),
        engine: engine.clone(),
        drafts,
        unreadable: error.is_some(),
        save_error: error.map(Into::into),
        verdict: Verdict::default(),
        check: None,
        revision: 0,
        sending: None,
        inputs: HashMap::new(),
        replying: HashSet::new(),
        reply_errors: HashMap::new(),
        owner: None,
        viewed: HashMap::new(),
        save: Task::ready(()),
        writing: 0,
    });
    cx.default_global::<Registry>()
        .0
        .insert(key.to_string(), entity.clone());
    entity
}

impl Shared {
    /// The [`PrDrafts::key`] these are kept under.
    pub(super) fn key(&self) -> &str {
        &self.key
    }

    /// Whether these are the drafts kept under `key`.
    pub(super) fn is_of(&self, key: &str) -> bool {
        self.key == key
    }

    fn text(&self, field: &Field) -> &str {
        match field {
            Field::Comment => &self.drafts.comment,
            Field::Summary => &self.drafts.summary,
            Field::Reply(thread) => self.drafts.replies.get(thread).map_or("", String::as_str),
        }
    }

    fn set_text(&mut self, field: &Field, text: String) {
        match field {
            Field::Comment => self.drafts.comment = text,
            Field::Summary => self.drafts.summary = text,
            Field::Reply(thread) if text.is_empty() => {
                self.drafts.replies.remove(thread);
            }
            Field::Reply(thread) => {
                self.drafts.replies.insert(thread.clone(), text);
            }
        }
    }

    /// The box for `field`, holding what was typed before.
    pub(super) fn input(
        &mut self,
        field: Field,
        placeholder: &'static str,
        rows: (usize, usize),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        if let Some((input, _)) = self.inputs.get(&field) {
            return input.clone();
        }
        let text = self.text(&field).to_string();
        let input = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .auto_grow(rows.0, rows.1)
                .placeholder(placeholder);
            state.set_value(text, window, cx);
            state
        });
        let of = field.clone();
        let subscription =
            cx.subscribe(
                &input,
                move |this, input, event: &InputEvent, cx| match event {
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => cx.emit(Submit(of.clone())),
                    InputEvent::Change => {
                        let text = input.read(cx).value().to_string();
                        if this.text(&of) != text {
                            this.set_text(&of, text);
                            this.save(cx);
                        }
                        cx.notify();
                    }
                    _ => {}
                },
            );
        self.inputs.insert(field, (input.clone(), subscription));
        input
    }

    /// The box for `field`, if one was made.
    pub(super) fn existing(&self, field: &Field) -> Option<Entity<TextareaState>> {
        self.inputs.get(field).map(|(input, _)| input.clone())
    }

    /// Whether anything typed here has not reached the host.
    pub(super) fn has_text(&self) -> bool {
        let typed = |text: &String| !text.trim().is_empty();
        !self.drafts.comments.is_empty()
            || typed(&self.drafts.summary)
            || typed(&self.drafts.comment)
            || self.drafts.replies.values().any(typed)
    }

    /// Whether something typed here would be gone after a quit.
    pub(super) fn has_unsaved_text(&self) -> bool {
        let lost = self.unreadable || self.save_error.is_some() || self.writing > 0;
        lost && self.has_text()
    }

    /// What is typed in the box for `field`.
    pub(super) fn typed(&self, field: &Field) -> String {
        self.text(field).trim().to_string()
    }

    /// Empties `field` if it still says what was sent. Its box is made anew on the next frame.
    pub(super) fn clear_sent(&mut self, field: Field, sent: &str, cx: &mut Context<Self>) {
        if self.text(&field).trim() == sent {
            self.forget(field, cx);
        }
    }

    pub(super) fn forget(&mut self, field: Field, cx: &mut Context<Self>) {
        self.set_text(&field, String::new());
        self.inputs.remove(&field);
        self.save(cx);
        cx.notify();
    }

    /// Writes the drafts in the background, after the writes asked for before.
    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        if self.unreadable {
            return;
        }
        let (engine, key, drafts) = (self.engine.clone(), self.key.clone(), self.drafts.clone());
        let before = std::mem::replace(&mut self.save, Task::ready(()));
        self.writing += 1;
        self.save = cx.spawn(async move |this, cx| {
            before.await;
            let written = cx
                .background_spawn(async move { engine.save_pr_drafts(&key, &drafts) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.writing -= 1;
                let error = written.err().map(|error| {
                    log::warn!("could not keep the draft: {error}");
                    SharedString::from("This draft could not be saved.")
                });
                if this.save_error != error {
                    this.save_error = error;
                    cx.notify();
                }
            });
        });
    }

    /// Adds a line comment written on commit `head`.
    pub(super) fn add_comment(
        &mut self,
        mut comment: DraftComment,
        head: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.sending == Some(Sending::Review) {
            return Err("Wait for the review to be submitted.".to_string());
        }
        let used = self.drafts.comments.iter().map(|c| c.id).max().unwrap_or(0);
        self.drafts.last_id = self.drafts.last_id.max(used) + 1;
        comment.id = self.drafts.last_id;
        comment.head = head.to_string();
        self.drafts.comments.push(comment);
        // It may be older than what was looked at.
        self.check = None;
        self.save(cx);
        cx.notify();
        Ok(())
    }

    /// Says that older line comments are being looked for in the diff of commit `head`. The
    /// answer is taken with the number given here.
    pub(super) fn start_check(&mut self, head: String, cx: &mut Context<Self>) -> u64 {
        self.revision += 1;
        self.check = Some((head, Check::Running));
        cx.notify();
        self.revision
    }

    /// Takes what was found of the line comments `looked_for` in the diff of commit `head`. One
    /// that changed or went since is left as it is.
    pub(super) fn checked(
        &mut self,
        head: String,
        revision: u64,
        looked_for: &[DraftComment],
        moved: Result<Vec<DraftComment>, String>,
        cx: &mut Context<Self>,
    ) {
        if self.revision != revision || self.check.as_ref() != Some(&(head.clone(), Check::Running))
        {
            return;
        }
        let ok = moved.is_ok();
        match moved {
            Ok(moved) => {
                for comment in moved {
                    if let Some(draft) = self
                        .drafts
                        .comments
                        .iter_mut()
                        .find(|d| d.id == comment.id && looked_for.contains(d))
                    {
                        *draft = comment;
                    }
                }
                self.save(cx);
            }
            Err(error) => log::warn!("could not place the line comments: {error}"),
        }
        self.check = Some((head, if ok { Check::Done } else { Check::Failed }));
        cx.notify();
    }

    /// Drops the line comments in `ids`.
    pub(super) fn remove_comments(&mut self, ids: &[u64], cx: &mut Context<Self>) {
        self.drafts.comments.retain(|c| !ids.contains(&c.id));
        self.save(cx);
        cx.notify();
    }

    /// Whether a review was sent off with no sure answer, here or before a restart. Nothing of
    /// it goes again until the reader decides.
    pub(super) fn interrupted(&self) -> bool {
        self.drafts.in_flight && self.sending != Some(Sending::Review)
    }

    /// Saves that a review is on its way. It is only sent once this answers `true`.
    pub(super) fn mark_in_flight(
        &mut self,
        cx: &mut Context<Self>,
    ) -> async_channel::Receiver<bool> {
        self.drafts.in_flight = true;
        cx.notify();
        let (tx, saved) = async_channel::bounded(1);
        if self.unreadable {
            let _ = tx.try_send(true);
            return saved;
        }
        let (engine, key, drafts) = (self.engine.clone(), self.key.clone(), self.drafts.clone());
        // In the line of writes, so that no older text lands on top of a newer one.
        let before = std::mem::replace(&mut self.save, Task::ready(()));
        self.save = cx.spawn(async move |_, cx| {
            before.await;
            let written = cx
                .background_spawn(async move { engine.save_pr_drafts(&key, &drafts) })
                .await
                .inspect_err(|error| log::warn!("could not keep the draft: {error}"));
            let _ = tx.try_send(written.is_ok());
        });
        saved
    }

    /// The host has `part` of the review being sent.
    pub(super) fn posted(&mut self, part: Posted, body: &str, cx: &mut Context<Self>) {
        match part {
            Posted::Comment(id) => self.remove_comments(&[id], cx),
            Posted::Summary => self.clear_sent(Field::Summary, body, cx),
        }
    }

    /// The reader checked the host: what is left of the review may be sent, or is dropped.
    pub(super) fn decide_interrupted(&mut self, discard: bool, cx: &mut Context<Self>) {
        if !self.interrupted() {
            return;
        }
        self.drafts.in_flight = false;
        if discard {
            self.drafts.comments.clear();
            self.forget(Field::Summary, cx);
        } else {
            self.save(cx);
            cx.notify();
        }
    }

    /// Takes the answer of a review: what the host has now is dropped, the rest stays.
    pub(super) fn finish_review(
        &mut self,
        result: &ReviewResult,
        body: &str,
        cx: &mut Context<Self>,
    ) {
        self.sending = None;
        self.drafts.in_flight = result.error.as_ref().is_some_and(|error| error.unsure);
        self.remove_comments(&result.posted, cx);
        if result.body_posted {
            self.clear_sent(Field::Summary, body, cx);
        }
        if result.error.is_none() {
            self.verdict = Verdict::default();
        }
    }
}
