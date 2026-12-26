//! The transcript's row for a question the agent asked: how it ended and the
//! answers, with the questions behind a press.

use super::*;
use perihelion_engine::{QuestionEntry, QuestionRecord, QuestionState};
use transcript_actions::TraceLine;

/// One entry's answer as a line: the words, or the names of its files.
fn answered_with(entry: &QuestionEntry) -> Option<String> {
    let files = entry
        .files
        .iter()
        .filter_map(|file| Some(file.file_name()?.to_string_lossy().into_owned()));
    let parts: Vec<String> = entry.answer.iter().cloned().chain(files).collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

impl Workspace {
    pub(super) fn render_question_row(
        &self,
        item: &Item,
        expanded: bool,
        toggle: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(record) = QuestionRecord::of(item) else {
            return div().text_sm().child(item.text.clone()).into_any_element();
        };
        // A chat cut short by a crash leaves its record waiting.
        let state = match record.state {
            QuestionState::Waiting if item.status != ItemStatus::InProgress => {
                QuestionState::Withdrawn
            }
            state => state,
        };
        let preview: Vec<String> = record.entries.iter().filter_map(answered_with).collect();
        let head = TraceLine {
            icon: IconName::MessageCircleQuestionMark,
            verb: state.label(),
            subject: (!preview.is_empty()).then(|| preview.join(" · ").into()),
            failed: false,
        }
        .head(format!("question-{}", item.id).into(), expanded, toggle, cx);
        let palette = theme::palette(cx);
        v_flex()
            .gap_1p5()
            .text_sm()
            .child(head)
            .when(expanded, |this| {
                let entries = record.entries.iter().enumerate().map(|(ix, entry)| {
                    v_flex()
                        .gap_1()
                        .child(
                            TextView::markdown(
                                SharedString::from(format!("question-{}-{ix}", item.id)),
                                crate::math::shown(&entry.question, cx).into_owned(),
                            )
                            .selectable(true),
                        )
                        .children(answered_with(entry).map(|answer| {
                            div()
                                .text_color(palette.text_secondary)
                                .child(format!("Answer: {answer}"))
                        }))
                });
                this.child(
                    v_flex()
                        .ml(px(28.))
                        .px_3()
                        .py_2()
                        .gap_2()
                        .rounded(cx.theme().radius)
                        .bg(palette.inset)
                        .children(
                            record
                                .link
                                .as_ref()
                                .map(|host| div().text_xs().child(format!("Link to {host}"))),
                        )
                        .children(entries),
                )
            })
            .into_any_element()
    }
}
