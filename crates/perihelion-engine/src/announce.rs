//! What a screen reader is told about the open chat, as its turn goes.
//! The first look at a chat is silent, so opening one never replays it.

use std::collections::HashSet;

use perihelion_core::{Item, ItemId, ItemKind, ItemStatus, ThreadId};
use serde::{Deserialize, Serialize};

/// The longest step and agent message that are read out.
const STEP_MAX: usize = 120;
const MESSAGE_MAX: usize = 2_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScreenReaderAnnouncements {
    #[default]
    Status,
    Messages,
    Everything,
}

impl ScreenReaderAnnouncements {
    pub const ALL: [Self; 3] = [Self::Status, Self::Messages, Self::Everything];

    pub fn label(self) -> &'static str {
        match self {
            Self::Status => "Status only",
            Self::Messages => "Status and messages",
            Self::Everything => "Everything",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStatus {
    Working,
    Approval,
    Idle,
}

/// The open chat as it is now.
pub struct Activity<'a> {
    pub thread: &'a ThreadId,
    pub level: ScreenReaderAnnouncements,
    pub status: TurnStatus,
    /// The approval that waits.
    pub request: Option<&'a str>,
    /// The turn that just ended failed.
    pub failed: bool,
    pub items: &'a [Item],
}

/// What there is to say now.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Heard {
    /// Another chat: forget what was said.
    pub reset: bool,
    pub status: Option<String>,
    /// Finished messages, with the status behind them when both arrive at once,
    /// since readers take two regions written together in either order.
    pub messages: Option<String>,
    /// A step the reader has not heard.
    pub step: Option<String>,
    /// The turn is on no step any more, so one that waits is stale.
    pub no_step: bool,
}

struct Memory {
    thread: ThreadId,
    level: ScreenReaderAnnouncements,
    status: TurnStatus,
    request: Option<String>,
    /// The latest prompt while the chat was idle, and that of the turn under way.
    idle_prompt: Option<ItemId>,
    turn_prompt: Option<ItemId>,
    said: HashSet<ItemId>,
    step: Option<String>,
}

#[derive(Default)]
pub struct Announcer {
    memory: Option<Memory>,
}

impl Announcer {
    /// Forgets the chat, so the next look at one is silent.
    pub fn clear(&mut self) {
        self.memory = None;
    }

    pub fn update(&mut self, now: &Activity) -> Heard {
        let prompt_at = now
            .items
            .iter()
            .rposition(|item| item.kind == ItemKind::UserMessage);
        let prompt = prompt_at.map(|ix| &now.items[ix].id);
        let turn = &now.items[prompt_at.map_or(0, |ix| ix + 1)..];
        let messages = match now.level {
            ScreenReaderAnnouncements::Status => Vec::new(),
            _ => finished_messages(turn),
        };
        let step = (now.level == ScreenReaderAnnouncements::Everything
            && now.status == TurnStatus::Working)
            .then(|| step_label(turn))
            .flatten();

        let Some(memory) = self.memory.as_mut().filter(|m| m.thread == *now.thread) else {
            let idle = now.status == TurnStatus::Idle;
            self.memory = Some(Memory {
                thread: now.thread.clone(),
                level: now.level,
                status: now.status,
                request: now.request.map(str::to_owned),
                idle_prompt: idle.then(|| prompt.cloned()).flatten(),
                turn_prompt: (!idle).then(|| prompt.cloned()).flatten(),
                said: messages.into_iter().map(|(id, _)| id).collect(),
                step,
            });
            return Heard {
                reset: true,
                no_step: true,
                ..Heard::default()
            };
        };

        let status = match now.status {
            TurnStatus::Idle => {
                let ended = memory.status != TurnStatus::Idle;
                memory.idle_prompt = prompt.cloned();
                memory.turn_prompt = None;
                ended.then(|| {
                    let stopped = now
                        .items
                        .last()
                        .is_some_and(|item| item.kind == ItemKind::RunInterruptResult);
                    match (now.failed, stopped) {
                        (true, _) => "Failed",
                        (false, true) => "Stopped",
                        (false, false) => "Done",
                    }
                })
            }
            working => {
                let started = memory.status == TurnStatus::Idle;
                if started {
                    memory.turn_prompt = None;
                }
                // Sending looks busy before the new prompt is in the history.
                let next_turn = match (&memory.turn_prompt, prompt) {
                    (Some(known), Some(prompt)) => known != prompt,
                    _ => false,
                };
                if next_turn
                    || memory.turn_prompt.is_none() && prompt != memory.idle_prompt.as_ref()
                {
                    memory.turn_prompt = prompt.cloned();
                }
                if working == TurnStatus::Approval {
                    (memory.status != TurnStatus::Approval
                        || memory.request.as_deref() != now.request)
                        .then_some("Needs approval")
                } else {
                    (started || next_turn).then_some("Working")
                }
            }
        };
        memory.status = now.status;
        memory.request = now.request.map(str::to_owned);

        // A new level starts from what the turn holds, so raising it replays nothing.
        let quiet = memory.level != now.level || now.status == TurnStatus::Idle;
        memory.level = now.level;
        let fresh: Vec<String> = messages
            .into_iter()
            .filter(|(id, _)| memory.said.insert(id.clone()))
            .map(|(_, item)| format!("Perihelion: {}", spoken_message(&item.text)))
            .filter(|_| !quiet)
            .collect();
        let new_step = (step != memory.step).then(|| step.clone()).flatten();
        memory.step = step;

        let mut heard = Heard {
            no_step: memory.step.is_none(),
            step: new_step,
            ..Heard::default()
        };
        if fresh.is_empty() {
            heard.status = status.map(str::to_owned);
        } else {
            let mut all = fresh;
            all.extend(status.map(str::to_owned));
            heard.messages = Some(as_one(&all));
        }
        heard
    }
}

/// The agent's messages it went on working after. A turn's closing reply is
/// left for the reader to read after "Done".
fn finished_messages(turn: &[Item]) -> Vec<(ItemId, &Item)> {
    let last_output = turn.iter().rposition(|item| {
        !matches!(
            item.kind,
            ItemKind::RunInterruptResult | ItemKind::HandoffMarker
        )
    });
    turn.iter()
        .enumerate()
        .filter(|(ix, item)| {
            item.kind == ItemKind::AssistantMessage
                && item.status != ItemStatus::InProgress
                && crate::html_render_of(item).is_none()
                && !item.text.trim().is_empty()
                && Some(*ix) < last_output
        })
        .map(|(_, item)| (item.id.clone(), item))
        .collect()
}

/// The step the turn is on; `None` when its newest output is not one.
/// Reasoning is never read.
fn step_label(turn: &[Item]) -> Option<String> {
    let item = turn.iter().rev().find(|item| {
        !matches!(
            item.kind,
            ItemKind::RunInterruptResult | ItemKind::HandoffMarker
        )
    })?;
    if item.kind == ItemKind::Reasoning {
        return Some("Thinking".to_owned());
    }
    if item.status == ItemStatus::Failed {
        return None;
    }
    let title = item.text.lines().next().unwrap_or_default();
    let label = match item.kind {
        ItemKind::CommandExecution => {
            let command = title.strip_prefix("Run ").unwrap_or(title);
            format!("Running {}", command.trim_matches('`'))
        }
        ItemKind::FileChange => {
            let path = item
                .detail
                .as_ref()
                .and_then(|detail| detail.get("path"))
                .and_then(|path| path.as_str())
                .unwrap_or(title);
            format!("Editing {path}")
        }
        ItemKind::ToolCall => title.to_owned(),
        _ => return None,
    };
    let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
    match cut(&label, STEP_MAX) {
        Some(kept) => Some(format!("{}…", kept.trim_end())),
        None => (!label.is_empty()).then_some(label),
    }
}

/// `text` cut to `max` characters, or `None` when it fits.
fn cut(text: &str, max: usize) -> Option<&str> {
    text.char_indices().nth(max).map(|(end, _)| &text[..end])
}

fn spoken_message(text: &str) -> String {
    match cut(text, MESSAGE_MAX) {
        Some(kept) => format!("{} More in the thread.", plain_text(kept)),
        None => plain_text(text),
    }
}

/// The words of `markdown`, without its marks.
fn plain_text(source: &str) -> String {
    use markdown::mdast::Node;
    fn walk(node: &Node, out: &mut String) {
        match node {
            Node::Text(text) => out.push_str(&text.value),
            Node::InlineCode(code) => out.push_str(&code.value),
            Node::Code(code) => out.push_str(&code.value),
            Node::Image(image) => out.push_str(&image.alt),
            _ => {}
        }
        for child in node.children().into_iter().flatten() {
            walk(child, out);
        }
        // Blocks stand apart; marks inside a sentence add nothing.
        if matches!(
            node,
            Node::Paragraph(_)
                | Node::Heading(_)
                | Node::Code(_)
                | Node::TableCell(_)
                | Node::Break(_)
        ) {
            out.push(' ');
        }
    }
    let mut out = String::new();
    match markdown::to_mdast(source, &markdown::ParseOptions::gfm()) {
        Ok(tree) => walk(&tree, &mut out),
        Err(_) => out.push_str(source),
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One write, since a second write to a region replaces the first unheard.
fn as_one(texts: &[String]) -> String {
    let last = texts.len().saturating_sub(1);
    texts
        .iter()
        .enumerate()
        .map(|(ix, text)| {
            if ix == last || text.ends_with(['.', '!', '?', ':', '…']) {
                text.clone()
            } else {
                format!("{text}.")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ScreenReaderAnnouncements::{Everything, Messages, Status};

    fn item(kind: ItemKind, text: &str) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: ThreadId::generate(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind,
            text: text.to_owned(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        }
    }

    fn look(
        announcer: &mut Announcer,
        thread: &ThreadId,
        level: ScreenReaderAnnouncements,
        status: TurnStatus,
        items: &[Item],
    ) -> Heard {
        announcer.update(&Activity {
            thread,
            level,
            status,
            request: (status == TurnStatus::Approval).then_some("r1"),
            failed: false,
            items,
        })
    }

    #[test]
    fn a_turn_is_said_once_and_reasoning_never() {
        use TurnStatus::{Approval, Idle, Working};
        let thread = ThreadId::generate();
        let mut announcer = Announcer::default();
        let mut items = vec![item(ItemKind::UserMessage, "old")];
        let first = look(&mut announcer, &thread, Everything, Idle, &items);
        assert!(first.reset && first.status.is_none());

        let started = look(&mut announcer, &thread, Everything, Working, &items);
        assert_eq!(started.status.as_deref(), Some("Working"));
        // The prompt lands after the chat already looked busy: no second "Working".
        items.push(item(ItemKind::UserMessage, "go"));
        let sent = look(&mut announcer, &thread, Everything, Working, &items);
        assert_eq!(sent.status, None);

        items.push(item(ItemKind::Reasoning, "secret thought"));
        let thinking = look(&mut announcer, &thread, Everything, Working, &items);
        assert_eq!(thinking.step.as_deref(), Some("Thinking"));

        items.push(item(ItemKind::AssistantMessage, "**Looking** at `it`."));
        items.push(item(ItemKind::CommandExecution, "Run `ls -l`"));
        let step = look(&mut announcer, &thread, Everything, Working, &items);
        assert_eq!(step.messages.as_deref(), Some("Perihelion: Looking at it."));
        assert_eq!(step.step.as_deref(), Some("Running ls -l"));
        let same = look(&mut announcer, &thread, Everything, Working, &items);
        assert_eq!(
            same,
            Heard {
                no_step: false,
                ..Heard::default()
            }
        );

        let asked = look(&mut announcer, &thread, Everything, Approval, &items);
        assert_eq!(asked.status.as_deref(), Some("Needs approval"));
        let still = look(&mut announcer, &thread, Everything, Approval, &items);
        assert_eq!(still.status, None);
        // The step is read again once the approval is answered.
        let resumed = look(&mut announcer, &thread, Everything, Working, &items);
        assert_eq!((resumed.status, resumed.step.is_some()), (None, true));

        items.push(item(ItemKind::AssistantMessage, "All done."));
        let done = look(&mut announcer, &thread, Everything, Idle, &items);
        assert_eq!(done.status.as_deref(), Some("Done"));
        assert_eq!(done.messages, None);
    }

    #[test]
    fn only_the_status_level_says_only_the_status() {
        let thread = ThreadId::generate();
        let mut announcer = Announcer::default();
        let mut items = vec![item(ItemKind::UserMessage, "go")];
        look(&mut announcer, &thread, Status, TurnStatus::Working, &items);
        items.push(item(ItemKind::AssistantMessage, "Looking."));
        items.push(item(ItemKind::ToolCall, "Read x"));
        let heard = look(&mut announcer, &thread, Status, TurnStatus::Working, &items);
        assert_eq!((heard.messages, heard.step), (None, None));
        // Raising the level replays nothing already there.
        let raised = look(
            &mut announcer,
            &thread,
            Messages,
            TurnStatus::Working,
            &items,
        );
        assert_eq!(raised.messages, None);
        // Another chat starts silent.
        let other = look(
            &mut announcer,
            &ThreadId::generate(),
            Messages,
            TurnStatus::Working,
            &items,
        );
        assert!(other.reset && other.status.is_none());
    }

    #[test]
    fn long_messages_are_cut() {
        let spoken = spoken_message(&"é".repeat(MESSAGE_MAX + 5));
        assert!(spoken.ends_with(" More in the thread."));
        assert_eq!(
            spoken.chars().count(),
            MESSAGE_MAX + " More in the thread.".len()
        );
    }
}
