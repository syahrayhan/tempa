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
                let entries = record
                    .entries
                    .iter()
                    .enumerate()
                    .map(|(ix, entry)| {
                        v_flex()
                            .gap_1()
                            .child(
                                TextView::markdown(
                                    SharedString::from(format!("question-{}-{ix}", item.id)),
                                    crate::math::shown(&entry.question, cx).into_owned(),
                                )
                                .selectable(true),
                            )
                            .children(entry.answer.as_ref().map(|answer| {
                                div()
                                    .text_color(palette.text_secondary)
                                    .child(format!("Answer: {answer}"))
                            }))
                            .child(self.answer_chips(item, ix, &entry.files, cx))
                    })
                    .collect::<Vec<_>>();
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

    /// The files of an answer, shown and opened as a sent message's are.
    fn answer_chips(
        &self,
        item: &Item,
        entry: usize,
        files: &[std::path::PathBuf],
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        h_flex()
            .gap_1()
            .flex_wrap()
            .children(files.iter().enumerate().map(|(ix, path)| {
                let name = composer_attachments::safe_label(
                    &path.file_name().unwrap_or_default().to_string_lossy(),
                );
                let icon = if crate::attachment_preview::image_format(path).is_some() {
                    IconName::Image
                } else {
                    IconName::FileText
                };
                let (id, created_at, path) = (item.id.clone(), item.created_at, path.clone());
                Button::new(SharedString::from(format!("answer-file-{id}-{entry}-{ix}")))
                    .ghost()
                    .small()
                    .icon(icon)
                    .max_w(px(260.))
                    .min_w_0()
                    .accessibility_label(format!("Preview sent attachment {name}"))
                    .tooltip(format!("Preview {name} from this message"))
                    .child(div().min_w_0().truncate().text_xs().child(name))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_answer_file(&id, created_at, path.clone(), window, cx);
                    }))
            }))
    }
}
