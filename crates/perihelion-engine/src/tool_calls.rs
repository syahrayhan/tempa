//! "Tool calls in chat": which history items the conversation leaves out.
//! Only the view changes; the history, the export and search keep everything.

use perihelion_core::{Item, ItemKind, ItemStatus};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolCallVisibility {
    #[default]
    ShowAll,
    HideSuccessful,
    HideAll,
    Zen,
}

impl ToolCallVisibility {
    pub const ALL: [Self; 4] = [
        Self::ShowAll,
        Self::HideSuccessful,
        Self::HideAll,
        Self::Zen,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ShowAll => "Show all",
            Self::HideSuccessful => "Hide successful",
            Self::HideAll => "Hide all",
            Self::Zen => "Zen",
        }
    }
}

/// Which of `items` the chat leaves out, one flag each. `running` says the
/// latest turn is still being worked on. Errors, plans, markers and published
/// pages are never left out.
pub fn hidden_items(items: &[Item], shown: ToolCallVisibility, running: bool) -> Vec<bool> {
    use ToolCallVisibility::{HideAll, HideSuccessful, ShowAll, Zen};
    let tool = |kind| {
        matches!(
            kind,
            ItemKind::ToolCall | ItemKind::CommandExecution | ItemKind::FileChange
        )
    };
    let mut hidden: Vec<bool> = items
        .iter()
        .map(|item| match shown {
            ShowAll => false,
            HideSuccessful => tool(item.kind) && item.status == ItemStatus::Completed,
            HideAll => tool(item.kind),
            Zen => tool(item.kind) || item.kind == ItemKind::Reasoning,
        })
        .collect();
    if shown != Zen {
        return hidden;
    }
    // Zen also hides what the agent says on the way: a turn keeps its last
    // words, and only once it is over. Pictures without words stay.
    let said = |item: &Item| {
        item.kind == ItemKind::AssistantMessage
            && crate::html_render_of(item).is_none()
            && !item.text.trim().is_empty()
    };
    let mut start = 0;
    while start < items.len() {
        let end = items[start + 1..]
            .iter()
            .position(|item| item.kind == ItemKind::UserMessage)
            .map_or(items.len(), |next| start + 1 + next);
        let turn = &items[start..end];
        let answering = end == items.len() && running;
        // A turn the next prompt cut short, as a steer does, keeps its words
        // only when nothing was left to do after them.
        let cut = end < items.len()
            && turn
                .iter()
                .any(|item| item.kind == ItemKind::RunInterruptResult);
        let answer = (!answering)
            .then(|| turn.iter().rposition(said))
            .flatten()
            .filter(|&ix| {
                !cut || !turn[ix + 1..]
                    .iter()
                    .any(|item| tool(item.kind) || item.kind == ItemKind::Reasoning)
            });
        for (ix, item) in turn.iter().enumerate() {
            if said(item) && Some(ix) != answer {
                hidden[start + ix] = true;
            }
        }
        start = end;
    }
    hidden
}

#[cfg(test)]
mod tests {
    use super::*;
    use perihelion_core::{ItemId, ThreadId};

    fn item(kind: ItemKind, status: ItemStatus, text: &str) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: ThreadId::generate(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind,
            text: text.to_owned(),
            detail: None,
            status,
            run_status: None,
            created_at: 0,
        }
    }

    #[test]
    fn each_mode_hides_what_it_says_and_never_errors_or_pages() {
        use ItemKind::*;
        use ItemStatus::*;
        let mut page = item(AssistantMessage, Completed, "Visual: Sales");
        page.detail = Some(serde_json::json!({"html_render": {"title": "Sales", "height": 1}}));
        let items = [
            item(UserMessage, Completed, "go"),
            item(Reasoning, Completed, "hm"),
            item(AssistantMessage, Completed, "Looking."),
            item(CommandExecution, Completed, "ls"),
            item(ToolCall, Failed, "Read x"),
            item(FileChange, InProgress, "a.rs"),
            item(Error, Completed, "boom"),
            page,
            item(AssistantMessage, Completed, "Done."),
            item(AssistantMessage, Completed, ""),
            item(UserMessage, Completed, "again"),
            item(AssistantMessage, InProgress, "Working on it."),
        ];
        let of = |shown, running| {
            hidden_items(&items, shown, running)
                .iter()
                .enumerate()
                .filter_map(|(ix, hidden)| hidden.then_some(ix))
                .collect::<Vec<_>>()
        };
        assert_eq!(of(ToolCallVisibility::ShowAll, true), [0; 0]);
        assert_eq!(of(ToolCallVisibility::HideSuccessful, true), [3]);
        assert_eq!(of(ToolCallVisibility::HideAll, true), [3, 4, 5]);
        // The answer of the running turn waits for its end.
        assert_eq!(of(ToolCallVisibility::Zen, true), [1, 2, 3, 4, 5, 11]);
        assert_eq!(of(ToolCallVisibility::Zen, false), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn zen_keeps_only_a_finished_answer_before_a_steer() {
        use ItemKind::*;
        use ItemStatus::*;
        let items = [
            item(UserMessage, Completed, "go"),
            item(AssistantMessage, Completed, "Looking."),
            item(CommandExecution, Failed, "ls"),
            item(RunInterruptResult, Completed, "stopped"),
            item(UserMessage, Completed, "look elsewhere"),
            item(CommandExecution, Completed, "ls"),
            item(AssistantMessage, Completed, "Here it is."),
            item(RunInterruptResult, Completed, "stopped"),
            item(UserMessage, Completed, "thanks"),
        ];
        let hidden = hidden_items(&items, ToolCallVisibility::Zen, false);
        assert!(hidden[1], "words on the way");
        assert!(!hidden[6], "a finished answer");
        // The same cut with no prompt after it is a stop: the reader sees how far it got.
        assert!(!hidden_items(&items[..4], ToolCallVisibility::Zen, false)[1]);
    }
}
