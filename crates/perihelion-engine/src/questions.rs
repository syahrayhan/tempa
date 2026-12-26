//! A question the agent asked, as the history keeps it: what was asked, what
//! was answered and how it ended. Exports, handoffs and copies of a chat read
//! the item's text; the transcript reads the record in its detail.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use perihelion_acp::{Answer, Answers, Elicitation, Question, QuestionKind};
use perihelion_core::{Item, ThreadId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Engine, Error, Result};

const DETAIL_KEY: &str = "question";

/// The files attached to each question's answer, by question id.
pub type AnswerFiles = BTreeMap<String, Vec<PathBuf>>;

/// How a question ended, or that it has not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionState {
    /// The agent waits for the user.
    Waiting,
    /// The user answered.
    Answered,
    /// The user dismissed it without answering.
    Dismissed,
    /// The turn ended, or the agent took it back, before an answer.
    Withdrawn,
    /// The agent said a link's visit was over before the user opened it.
    Completed,
}

impl QuestionState {
    /// The row's label, T3 Code's where it has one.
    pub fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Input requested",
            Self::Answered => "Answered questions",
            Self::Dismissed => "Question dismissed",
            Self::Withdrawn => "Question not answered",
            Self::Completed => "Completed by the agent",
        }
    }
}

/// One question and its answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionEntry {
    /// The question, as Markdown.
    pub question: String,
    /// What was answered; `None` while there is no answer.
    pub answer: Option<String>,
    /// The files kept with the answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<PathBuf>,
}

/// What a question item records.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionRecord {
    /// How it ended.
    pub state: QuestionState,
    /// The host of a link question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// The questions, in order.
    pub entries: Vec<QuestionEntry>,
}

impl QuestionRecord {
    /// The record of a question item.
    pub fn of(item: &Item) -> Option<Self> {
        serde_json::from_value(item.detail.as_ref()?.get(DETAIL_KEY)?.clone()).ok()
    }

    pub(crate) fn detail(&self) -> Value {
        json!({ (DETAIL_KEY): self })
    }

    pub(crate) fn asked(message: &str, elicitation: &Elicitation) -> Self {
        let entry = |question: &str| QuestionEntry {
            question: question.to_owned(),
            answer: None,
            files: Vec::new(),
        };
        let (link, entries) = match elicitation {
            Elicitation::Link(link) => (Some(link.host.clone()), vec![entry(message)]),
            Elicitation::Form(form) => (
                None,
                form.questions.iter().map(|q| entry(&q.text)).collect(),
            ),
        };
        Self {
            state: QuestionState::Waiting,
            link,
            entries,
        }
    }

    pub(crate) fn answered(
        &mut self,
        elicitation: &Elicitation,
        answers: &Answers,
        files: &AnswerFiles,
    ) {
        self.state = QuestionState::Answered;
        let Elicitation::Form(form) = elicitation else {
            return;
        };
        for (entry, question) in self.entries.iter_mut().zip(&form.questions) {
            let answer = answers.get(&question.id);
            entry.answer = answer.and_then(|a| answer_text(question, &a.chosen, a.text.as_deref()));
            entry.files = files.get(&question.id).cloned().unwrap_or_default();
        }
    }

    /// The item's text: the label, then each question and its answer.
    pub fn text(&self) -> String {
        let mut out = self.state.label().to_owned();
        if let Some(host) = &self.link {
            out.push_str(&format!("\nLink to {host}"));
        }
        for entry in &self.entries {
            out.push_str("\n\n");
            out.push_str(&entry.question);
            if let Some(answer) = &entry.answer {
                out.push_str(&format!("\nAnswer: {answer}"));
            }
            for file in &entry.files {
                out.push_str(&format!("\nAttached: {}", file.display()));
            }
        }
        out
    }
}

/// What a question was answered, to read: option labels and typed words. A
/// secret is never written down.
fn answer_text(question: &Question, chosen: &[String], text: Option<&str>) -> Option<String> {
    let text = text.map(str::trim).filter(|t| !t.is_empty());
    if question.secret {
        return text.map(|_| "(hidden)".to_owned());
    }
    let mut parts: Vec<&str> = chosen
        .iter()
        .filter_map(|value| {
            let option = question.options.iter().find(|o| o.value == *value)?;
            Some(option.label.as_str())
        })
        .collect();
    parts.extend(text);
    if parts.is_empty() {
        let none_selected = question.kind == QuestionKind::Many && !question.required;
        return none_selected.then(|| "None selected".to_owned());
    }
    Some(parts.join(", "))
}

/// What goes to the agent when files were attached: each answer with a line
/// for each file, as T3 Code writes them. A picked option is named before the
/// lines, so that typed words standing for the choice do not drop it.
pub fn answers_with_files(
    elicitation: &Elicitation,
    answers: &Answers,
    files: &AnswerFiles,
) -> Answers {
    let mut out = answers.clone();
    let Elicitation::Form(form) = elicitation else {
        return out;
    };
    let quoted = |text: &str| Value::from(text).to_string();
    for question in &form.questions {
        let Some(paths) = files.get(&question.id).filter(|paths| !paths.is_empty()) else {
            continue;
        };
        let lines: Vec<String> = paths
            .iter()
            .map(|path| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let picture = path.extension().is_some_and(|ext| {
                    ["png", "jpg", "jpeg", "gif", "webp"]
                        .iter()
                        .any(|known| ext.eq_ignore_ascii_case(known))
                });
                let kind = if picture { "image" } else { "file" };
                format!(
                    "Attached {kind} {}: {}",
                    quoted(&name),
                    quoted(&path.to_string_lossy())
                )
            })
            .collect();
        let answer = out.entry(question.id.clone()).or_default();
        let said = match answer.text.take().filter(|text| !text.trim().is_empty()) {
            Some(typed) => Some(typed),
            None if answer.chosen.is_empty() => None,
            None => answer_text(question, &answer.chosen, None),
        };
        let lines = lines.join("\n");
        answer.text = Some(match said {
            Some(said) => format!("{said}\n\n{lines}"),
            None => lines,
        });
    }
    out
}

/// Where the files of answers are kept: a folder for each chat, and in it one
/// for each file.
const FILES: &str = "question-files";

impl Engine {
    fn answer_files_dir(&self, thread: &ThreadId) -> PathBuf {
        self.inner.data_dir.join(FILES).join(thread.to_string())
    }

    /// Copies `path` into a folder of its own under the chat's. A real copy,
    /// not a link: the history must not change with the user's file, and the
    /// preview opens only a file with one name.
    fn copy_answer_file(&self, thread: &ThreadId, path: &Path) -> std::io::Result<PathBuf> {
        let name = path.file_name().unwrap_or_default();
        let folder = self
            .answer_files_dir(thread)
            .join(uuid::Uuid::now_v7().to_string());
        let to = folder.join(name);
        std::fs::create_dir_all(&folder)?;
        if let Err(error) = std::fs::copy(path, &to) {
            let _ = std::fs::remove_dir_all(&folder);
            return Err(error);
        }
        Ok(to)
    }

    /// Copies the files of an answer into the chat's own folder, so they last
    /// as long as the history that names them.
    pub fn keep_answer_files(&self, thread: &ThreadId, files: &AnswerFiles) -> Result<AnswerFiles> {
        let mut kept = AnswerFiles::new();
        for (question, paths) in files {
            for path in paths {
                match self.copy_answer_file(thread, path) {
                    Ok(to) => kept.entry(question.clone()).or_default().push(to),
                    Err(error) => {
                        self.drop_answer_files(&kept);
                        return Err(Error::io(format!("copying {}", path.display()), error));
                    }
                }
            }
        }
        Ok(kept)
    }

    /// Gives an item copied into another chat its own copies of the answer
    /// files, so they outlast the chat they came from. A file that can't be
    /// copied keeps its old path. Says whether the item changed.
    pub(crate) fn own_answer_files(&self, item: &mut Item) -> bool {
        let Some(mut record) = QuestionRecord::of(item) else {
            return false;
        };
        let mut changed = false;
        for path in record.entries.iter_mut().flat_map(|entry| &mut entry.files) {
            if let Ok(own) = self.copy_answer_file(&item.thread_id, path) {
                *path = own;
                changed = true;
            }
        }
        if changed {
            item.text = record.text();
            if let Some(detail) = &mut item.detail {
                detail[DETAIL_KEY] = json!(record);
            }
        }
        changed
    }

    /// Removes copies made for an answer that did not go out.
    pub fn drop_answer_files(&self, files: &AnswerFiles) {
        for path in files.values().flatten() {
            self.drop_answer_file(path);
        }
    }

    /// Removes a copy this made; any other path stays.
    fn drop_answer_file(&self, path: &Path) {
        let root = self.inner.data_dir.join(FILES);
        if let Some(folder) = path.parent()
            && folder.parent().and_then(Path::parent) == Some(root.as_path())
        {
            let _ = std::fs::remove_dir_all(folder);
        }
    }

    pub(crate) fn forget_answer_files(&self, thread: &ThreadId) {
        let _ = std::fs::remove_dir_all(self.answer_files_dir(thread));
    }

    /// The files of answers from run `ordinal` on go with those messages.
    /// Only the chat's own copies: a record may name another chat's file.
    pub(crate) fn drop_rewound_answer_files(&self, thread: &ThreadId, ordinal: u32) -> Result<()> {
        let own = self.answer_files_dir(thread);
        for item in self.inner.store.list_items(thread)? {
            if item.run_ordinal >= ordinal
                && let Some(record) = QuestionRecord::of(&item)
            {
                for path in record.entries.iter().flat_map(|entry| &entry.files) {
                    if let Some(folder) = path.parent()
                        && folder.parent() == Some(own.as_path())
                    {
                        let _ = std::fs::remove_dir_all(folder);
                    }
                }
            }
        }
        Ok(())
    }
}

/// What `message` answers `question` with, as T3 Code's `thread send` reads
/// it: an option it names, else the words themselves where the question takes
/// its own. `None`: it does not answer it.
pub fn message_answer(question: &Question, message: &str) -> Option<Answer> {
    let many = question.kind == QuestionKind::Many;
    if many && question.min_selections > 1 {
        return None;
    }
    let text = message.trim();
    let own = || {
        (question.custom && question.accepts(text)).then(|| Answer {
            chosen: Vec::new(),
            text: Some(text.to_owned()),
        })
    };
    if matches!(
        question.kind,
        QuestionKind::Text | QuestionKind::Number { .. }
    ) {
        return question.accepts(text).then(|| Answer {
            chosen: Vec::new(),
            text: Some(text.to_owned()),
        });
    }
    // Values are exact: two options can differ in whitespace only.
    let mut named: Vec<&str> = question
        .options
        .iter()
        .filter(|option| option.value == message)
        .map(|option| option.value.as_str())
        .collect();
    if named.is_empty() {
        named = question
            .options
            .iter()
            .filter(|option| option.label.trim() == text || option.value.trim() == text)
            .map(|option| option.value.as_str())
            .collect();
    }
    named.dedup();
    match named[..] {
        [value] => Some(Answer {
            chosen: vec![value.to_owned()],
            text: None,
        }),
        _ => own(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use perihelion_acp::QuestionOption;

    fn question(kind: QuestionKind, secret: bool) -> Question {
        Question {
            id: "q".into(),
            header: "H".into(),
            text: "Which?".into(),
            options: vec![QuestionOption {
                label: "Red".into(),
                description: String::new(),
                preview: String::new(),
                value: "r".into(),
            }],
            kind,
            min_selections: 0,
            max_selections: usize::MAX,
            required: false,
            custom: true,
            secret,
            default: None,
        }
    }

    #[test]
    fn answers_read_as_labels_and_a_secret_is_never_written() {
        let q = question(QuestionKind::Many, false);
        assert_eq!(
            answer_text(&q, &["r".into(), "gone".into()], Some(" more ")).as_deref(),
            Some("Red, more")
        );
        assert_eq!(answer_text(&q, &[], None).as_deref(), Some("None selected"));
        let secret = question(QuestionKind::Text, true);
        assert_eq!(
            answer_text(&secret, &[], Some("hunter2")).as_deref(),
            Some("(hidden)")
        );
        assert_eq!(answer_text(&secret, &[], None), None);
    }

    #[test]
    fn a_message_answers_a_question_only_when_it_can() {
        let picked = |kind, message: &str, custom| {
            let mut q = question(kind, false);
            q.custom = custom;
            message_answer(&q, message).map(|a| (a.chosen, a.text))
        };
        let red = Some((vec!["r".to_owned()], None));
        assert_eq!(picked(QuestionKind::One, " Red ", false), red);
        assert_eq!(picked(QuestionKind::Many, "r", false), red);
        let words = Some((Vec::new(), Some("blue".to_owned())));
        assert_eq!(picked(QuestionKind::One, "blue", true), words);
        assert_eq!(picked(QuestionKind::Text, "blue", false), words);
        assert_eq!(picked(QuestionKind::One, "blue", false), None);
        assert_eq!(
            picked(QuestionKind::Number { integer: true }, "blue", true),
            None
        );
        let mut two = question(QuestionKind::Many, false);
        two.min_selections = 2;
        assert!(message_answer(&two, "Red").is_none());
    }
}
