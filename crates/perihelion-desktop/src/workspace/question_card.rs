//! The card that takes the composer's place while an agent asks something, as
//! T3 Code's pending input panel. It keeps one draft per question, apart from
//! the composer's own, and hands the answers to its owner once.

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    text::TextView,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, WindowId, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_acp::{Answer, Answers, Elicitation, Question, QuestionKind};

use crate::motion::Button;
use crate::theme;

/// How long a single choice shows before the card goes on.
const ADVANCE_AFTER: Duration = Duration::from_millis(200);

/// What the user did with the card.
pub(super) enum CardEvent {
    /// Every question is answered.
    Send(Answers),
    /// The user turns the question down.
    Dismiss,
}

/// The typed answer of one question, in one window.
#[derive(Clone)]
enum Field {
    Secret(Entity<InputState>),
    Typed(Entity<TextareaState>),
}

impl Field {
    fn set(&self, text: &str, window: &mut Window, cx: &mut gpui_kit::App) {
        let text = text.to_owned();
        match self {
            Self::Secret(input) => {
                input.update(cx, |input, cx| input.set_value(text, window, cx));
            }
            Self::Typed(input) => {
                input.update(cx, |input, cx| input.set_value(text, window, cx));
            }
        }
    }

    fn focus_handle(&self, cx: &gpui_kit::App) -> FocusHandle {
        match self {
            Self::Secret(input) => input.focus_handle(cx),
            Self::Typed(input) => input.focus_handle(cx),
        }
    }
}

/// A field and the draft it last agreed with.
struct Drawn {
    field: Field,
    shows: String,
    _typing: Subscription,
}

pub(super) struct QuestionCard {
    message: String,
    elicitation: Elicitation,
    current: usize,
    collapsed: bool,
    /// The options picked, by question.
    chosen: Vec<Vec<String>>,
    /// The words typed, by question.
    typed: Vec<String>,
    /// A field belongs to the window it was made in.
    fields: HashMap<(WindowId, usize), Drawn>,
    /// The question each window last drew, to move the focus along.
    shown: HashMap<WindowId, usize>,
    focus: FocusHandle,
    /// Where the focus goes back to once the card is done.
    composer: Option<FocusHandle>,
    advance: Option<Task<()>>,
    /// Set once an answer or a dismissal has gone out.
    sent: bool,
    /// The user pressed the link of a link question.
    opened: bool,
}

impl EventEmitter<CardEvent> for QuestionCard {}

impl QuestionCard {
    pub(super) fn new(
        message: String,
        elicitation: Elicitation,
        composer: Option<FocusHandle>,
        cx: &mut Context<Self>,
    ) -> Self {
        let count = match &elicitation {
            Elicitation::Form(form) => form.questions.len(),
            Elicitation::Link(_) => 0,
        };
        Self {
            message,
            elicitation,
            current: 0,
            collapsed: false,
            chosen: vec![Vec::new(); count],
            typed: vec![String::new(); count],
            fields: HashMap::new(),
            shown: HashMap::new(),
            focus: cx.focus_handle(),
            composer,
            advance: None,
            sent: false,
            opened: false,
        }
    }

    /// Whether the user has opened the link it asks about.
    pub(super) fn opened(&self) -> bool {
        self.opened
    }

    /// Opens the link, which only a press does.
    fn open_link(&mut self, cx: &mut Context<Self>) {
        if let Elicitation::Link(link) = &self.elicitation {
            cx.open_url(&link.url);
            self.opened = true;
            cx.notify();
        }
    }

    /// The user says they are through with the link.
    fn done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sent {
            return;
        }
        self.sent = true;
        self.leave(window, cx);
        cx.emit(CardEvent::Send(Answers::new()));
        cx.notify();
    }

    /// The answer did not go out; the card takes it again.
    pub(super) fn retry(&mut self, cx: &mut Context<Self>) {
        self.sent = false;
        cx.notify();
    }

    /// The words typed into questions that are not secrets, to move to the
    /// composer when the question goes away unanswered.
    pub(super) fn drafts(&self) -> Vec<String> {
        let Elicitation::Form(form) = &self.elicitation else {
            return Vec::new();
        };
        form.questions
            .iter()
            .zip(&self.typed)
            .filter(|(question, text)| !question.secret && !text.trim().is_empty())
            .map(|(_, text)| text.trim().to_owned())
            .collect()
    }

    fn questions(&self) -> &[Question] {
        match &self.elicitation {
            Elicitation::Form(form) => &form.questions,
            Elicitation::Link(_) => &[],
        }
    }

    fn question(&self) -> Option<&Question> {
        self.questions().get(self.current)
    }

    /// Whether question `ix` has an answer that can be sent, or needs none.
    fn complete(&self, ix: usize) -> bool {
        let Some(question) = self.questions().get(ix) else {
            return false;
        };
        let text = self.typed[ix].trim();
        let picked = self.chosen[ix].len();
        let within = picked >= question.min_selections.max(1) && picked <= question.max_selections;
        if !text.is_empty() {
            question.accepts(text) && (picked == 0 || within)
        } else if picked > 0 {
            within
        } else {
            !question.required
        }
    }

    /// The answers, when every question is complete.
    fn answers(&self) -> Option<Answers> {
        let mut answers = Answers::new();
        for (ix, question) in self.questions().iter().enumerate() {
            if !self.complete(ix) {
                return None;
            }
            let text = self.typed[ix].trim();
            if self.chosen[ix].is_empty() && text.is_empty() {
                continue;
            }
            answers.insert(
                question.id.clone(),
                Answer {
                    chosen: self.chosen[ix].clone(),
                    text: (!text.is_empty()).then(|| text.to_owned()),
                },
            );
        }
        Some(answers)
    }

    fn go(&mut self, to: usize, cx: &mut Context<Self>) {
        if to < self.questions().len() {
            self.current = to;
            self.advance = None;
            cx.notify();
        }
    }

    /// The next question, or all of the answers from the last one.
    fn forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.advance = None;
        if self.sent || !self.complete(self.current) {
            return;
        }
        if self.current + 1 < self.questions().len() {
            return self.go(self.current + 1, cx);
        }
        let Some(answers) = self.answers() else {
            return;
        };
        self.sent = true;
        self.leave(window, cx);
        cx.emit(CardEvent::Send(answers));
        cx.notify();
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sent {
            return;
        }
        self.sent = true;
        self.advance = None;
        self.leave(window, cx);
        cx.emit(CardEvent::Dismiss);
        cx.notify();
    }

    fn leave(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(composer) = &self.composer {
            composer.focus(window, cx);
        }
    }

    /// Picks option `ix` of the shown question.
    fn choose(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.sent {
            return;
        }
        let Some(question) = self.question() else {
            return;
        };
        let Some(value) = question.options.get(ix).map(|option| option.value.clone()) else {
            return;
        };
        let (many, most) = (question.kind == QuestionKind::Many, question.max_selections);
        let current = self.current;
        self.typed[current].clear();
        let chosen = &mut self.chosen[current];
        if !many {
            *chosen = vec![value];
            self.advance = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(ADVANCE_AFTER).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.current == current {
                        this.forward(window, cx);
                    }
                });
            }));
        } else if let Some(at) = chosen.iter().position(|picked| *picked == value) {
            chosen.remove(at);
        } else if chosen.len() < most {
            chosen.push(value);
        }
        cx.notify();
    }

    /// The field of the shown question in this window, when it takes typing.
    fn field(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Field> {
        let question = self.question()?;
        if !question.custom {
            return None;
        }
        let secret = question.secret;
        let mut placeholder = if question.options.is_empty() {
            "Type your answer".to_owned()
        } else {
            "Type your own answer, or leave this blank to use the selected option".to_owned()
        };
        if let Some(default) = &question.default {
            placeholder = format!("{placeholder} (the agent's default: {default})");
        }
        let ix = self.current;
        let key = (window.window_handle().window_id(), ix);
        if !self.fields.contains_key(&key) {
            let entry = if secret {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .masked(true)
                });
                let typing =
                    cx.subscribe_in(&input, window, move |this, input, event, window, cx| {
                        let text = input.read(cx).value();
                        this.typing(ix, &text, event, window, cx)
                    });
                (Field::Secret(input), typing)
            } else {
                let input = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .auto_grow(1, 6)
                        .submit_on_enter(true)
                        .placeholder(placeholder)
                });
                let typing =
                    cx.subscribe_in(&input, window, move |this, input, event, window, cx| {
                        let text = input.read(cx).value();
                        this.typing(ix, &text, event, window, cx)
                    });
                (Field::Typed(input), typing)
            };
            let (field, typing) = entry;
            let drawn = Drawn {
                field,
                shows: String::new(),
                _typing: typing,
            };
            self.fields.insert(key, drawn);
        }
        let drawn = self.fields.get_mut(&key)?;
        // Another window, or a pick, changed the draft. What the user is typing
        // here has not reached the draft yet, so the field's value says nothing.
        if drawn.shows != self.typed[ix] {
            drawn.shows.clone_from(&self.typed[ix]);
            drawn.field.set(&self.typed[ix], window, cx);
        }
        Some(drawn.field.clone())
    }

    fn typing(
        &mut self,
        ix: usize,
        text: &str,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change if self.typed[ix] != text => {
                self.typed[ix] = text.to_owned();
                let key = (window.window_handle().window_id(), ix);
                if let Some(drawn) = self.fields.get_mut(&key) {
                    drawn.shows = text.to_owned();
                }
                // Words of one's own stand in for a picked option.
                if !text.is_empty() {
                    self.chosen[ix].clear();
                    self.advance = None;
                }
                cx.notify();
            }
            InputEvent::PressEnter { shift: false, .. } if ix == self.current => {
                self.forward(window, cx)
            }
            _ => {}
        }
    }

    /// 1 to 9 pick an option; with Alt while the answer box has the focus.
    fn digit(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        let Ok(digit @ 1..=9) = stroke.key.parse::<usize>() else {
            return;
        };
        let held = stroke.modifiers;
        if held.control || held.platform || held.shift || self.collapsed {
            return;
        }
        let key = (window.window_handle().window_id(), self.current);
        let typing = self
            .fields
            .get(&key)
            .is_some_and(|drawn| drawn.field.focus_handle(cx).is_focused(window));
        let offered = self.question().map_or(0, |question| question.options.len());
        if typing != held.alt || digit > offered {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        if !event.is_held {
            self.choose(digit - 1, window, cx);
        }
    }

    fn options(&self, question: &Question, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let palette = theme::palette(cx);
        let many = question.kind == QuestionKind::Many;
        let chosen = &self.chosen[self.current];
        question
            .options
            .iter()
            .enumerate()
            .map(|(ix, option)| {
                let picked = chosen.contains(&option.value);
                let mark = match (many, picked) {
                    (true, true) => IconName::SquareCheck,
                    (true, false) => IconName::Square,
                    (false, true) => IconName::CircleDot,
                    (false, false) => IconName::Circle,
                };
                let row = Button::new(SharedString::from(format!("question-option-{ix}")))
                    .ghost()
                    .w_full()
                    .h_auto()
                    .py_1p5()
                    .justify_start()
                    .accessibility_label(option.label.clone())
                    .toggled(picked)
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_start()
                            .gap_2()
                            .child(Icon::new(mark).size(px(16.)).flex_none())
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .child(div().text_sm().child(option.label.clone()))
                                    .when(!option.description.is_empty(), |this| {
                                        this.child(
                                            div()
                                                .text_xs()
                                                .text_color(palette.text_secondary)
                                                .child(option.description.clone()),
                                        )
                                    }),
                            )
                            .when(ix < 9, |this| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .text_xs()
                                        .text_color(palette.text_faint)
                                        .child((ix + 1).to_string()),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| this.choose(ix, window, cx)));
                v_flex()
                    .gap_1()
                    .child(row)
                    // Outside the button: a press on a single choice goes on.
                    .when(!option.preview.is_empty(), |this| {
                        this.child(
                            div()
                                .ml(px(32.))
                                .px_2()
                                .py_1()
                                .rounded(cx.theme().radius)
                                .bg(palette.inset)
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(option.preview.clone()),
                        )
                    })
                    .into_any_element()
            })
            .collect()
    }
}

impl Render for QuestionCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        let field = self.field(window, cx);
        // Takes the focus the composer had, and follows the question with it.
        let drawn = self
            .shown
            .insert(window.window_handle().window_id(), self.current);
        let take = match drawn {
            None => {
                window.focused(cx).is_none()
                    || self.composer.as_ref().is_some_and(|c| c.is_focused(window))
            }
            Some(before) => before != self.current && self.focus.contains_focused(window, cx),
        };
        if take {
            match &field {
                Some(field) => field.focus_handle(cx).focus(window, cx),
                None => self.focus.clone().focus(window, cx),
            }
        }
        let question = self.question().cloned();
        let count = self.questions().len();
        let last = self.current + 1 >= count;
        let link = match &self.elicitation {
            Elicitation::Link(link) => Some(link.host.clone()),
            Elicitation::Form(_) => None,
        };
        let heading = match &question {
            Some(question) if !question.header.is_empty() => question.header.clone(),
            _ if link.is_some() => "The agent asks you to open a link".to_owned(),
            _ => "The agent asks".to_owned(),
        };
        let text = question
            .as_ref()
            .map_or_else(|| self.message.clone(), |question| question.text.clone());
        let collapsed = self.collapsed;

        let header = h_flex()
            .gap_2()
            .child(
                Icon::new(IconName::MessageCircleQuestionMark)
                    .small()
                    .text_color(palette.warning),
            )
            .child(div().flex_1().min_w_0().truncate().text_sm().child(heading))
            .when(count > 1, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(palette.text_secondary)
                        .child(format!("{}/{count}", self.current + 1)),
                )
            })
            .child(
                Button::new("question-collapse")
                    .ghost()
                    .xsmall()
                    .icon(if collapsed {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .accessibility_label(if collapsed {
                        "Expand question"
                    } else {
                        "Collapse question"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.collapsed = !this.collapsed;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("question-dismiss")
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .accessibility_label("Dismiss question without answering")
                    .tooltip("Dismiss question without answering")
                    .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx))),
            );

        let footer = h_flex()
            .gap_1p5()
            .justify_end()
            .when(self.current > 0, |this| {
                this.child(
                    Button::new("question-previous")
                        .outline()
                        .small()
                        .label("Previous")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.go(this.current.saturating_sub(1), cx)
                        })),
                )
            })
            .when(count > 0, |this| {
                let ready = if last {
                    self.answers().is_some()
                } else {
                    self.complete(self.current)
                };
                let label = if !last {
                    "Next question"
                } else if count == 1 {
                    "Submit answer"
                } else {
                    "Submit answers"
                };
                this.child(
                    Button::new("question-submit")
                        .primary()
                        .small()
                        .label(label)
                        .disabled(!ready || self.sent)
                        .on_click(cx.listener(|this, _, window, cx| this.forward(window, cx))),
                )
            });

        let footer = match link {
            None => footer,
            Some(host) => footer
                .items_center()
                .child(
                    div()
                        .id("question-host")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(palette.text_secondary)
                        .child(format!("Link to {host}")),
                )
                .child(
                    Button::new("question-open-link")
                        .outline()
                        .small()
                        .icon(IconName::ExternalLink)
                        .label("Open link")
                        .on_click(cx.listener(|this, _, _, cx| this.open_link(cx))),
                )
                .child(
                    Button::new("question-done")
                        .primary()
                        .small()
                        .label("Done")
                        .disabled(self.sent)
                        .on_click(cx.listener(|this, _, window, cx| this.done(window, cx))),
                ),
        };

        v_flex()
            .id("question-card")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::digit))
            .w_full()
            .min_w_0()
            .p_3()
            .gap_2()
            .rounded(px(16.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(header)
            .when(collapsed, |this| {
                let line = text.lines().next().unwrap_or_default().to_owned();
                this.child(
                    div()
                        .truncate()
                        .text_sm()
                        .text_color(palette.text_secondary)
                        .child(line),
                )
            })
            .when(!collapsed, |this| {
                let body = v_flex()
                    .id("question-body")
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .gap_2()
                    .child(
                        div().text_sm().child(
                            TextView::markdown(
                                SharedString::from(format!("question-text-{}", self.current)),
                                crate::math::shown(&text, cx).into_owned(),
                            )
                            .selectable(true),
                        ),
                    )
                    .children(
                        question
                            .as_ref()
                            .map(|question| v_flex().gap_1().children(self.options(question, cx))),
                    );
                this.child(body)
            })
            .children(match field {
                Some(Field::Secret(input)) => Some(
                    Input::new(&input)
                        .aria_label("Your answer")
                        .into_any_element(),
                ),
                Some(Field::Typed(input)) => Some(
                    Textarea::new(&input)
                        .aria_label("Your answer")
                        .into_any_element(),
                ),
                None if count > 0 => Some(
                    div()
                        .text_sm()
                        .text_color(palette.text_secondary)
                        .child("Choose an option above")
                        .into_any_element(),
                ),
                None => None,
            })
            .child(footer)
    }
}
