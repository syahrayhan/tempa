//! Explicit, bounded transcript excerpts addressed by a source and destination
//! chat. This is a local composer action, not an additional agent tool.
use perihelion_core::{ItemKind, ThreadId};
use perihelion_core::{plain_citations, without_citations, without_cut_citations};

use crate::{Engine, Result};

const PREVIEW_MESSAGES: i64 = 8;
const EXCERPT_CHARS: i64 = 800;

/// One selectable quote from the source conversation.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChatExcerpt {
    pub kind: ItemKind,
    pub text: String,
    pub truncated: bool,
}

/// A snapshot of what the user may select for the destination draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatReferencePreview {
    pub source: ThreadId,
    pub destination: ThreadId,
    pub title: String,
    pub messages: Vec<ChatExcerpt>,
}

/// Divider preceding references that were already attached to a message.
pub use perihelion_core::CHAT_REFERENCE_DIVIDER as REFERENCE_DIVIDER;

impl Engine {
    /// Creates a preview only if two distinct, existing chats share a project.
    /// Missing, self and different-project references are indistinguishable.
    pub fn chat_reference_preview(
        &self,
        source: &ThreadId,
        destination: &ThreadId,
    ) -> Result<Option<ChatReferencePreview>> {
        if source == destination {
            return Ok(None);
        }
        let store = self.store();
        let (Some(source_thread), Some(destination_thread)) =
            (store.get_thread(source)?, store.get_thread(destination)?)
        else {
            return Ok(None);
        };
        if source_thread.project_id != destination_thread.project_id {
            return Ok(None);
        }

        let messages = store
            .recent_reference_messages(source, PREVIEW_MESSAGES, EXCERPT_CHARS)?
            .into_iter()
            .filter_map(|(kind, mut text, truncated)| {
                if kind == ItemKind::UserMessage {
                    // A whole block gives its quotes back; a cut one is dropped below.
                    text = plain_citations(&text).into_owned();
                }
                let mut text = text.as_str();
                if kind == ItemKind::UserMessage {
                    // Don't attach a former chat's attached files (the composer
                    // stores a line of @path references) or nested references.
                    if text.trim_start().starts_with('@') {
                        // The delimiter may be past the SQL excerpt bound. In
                        // that case there is no message text to show at all.
                        text = text.split_once("\n\n").map_or("", |(_, rest)| rest);
                    }
                    if let Some((message, _)) = text.split_once(REFERENCE_DIVIDER) {
                        text = message;
                    }
                    text = if truncated {
                        without_cut_citations(text)
                    } else {
                        without_citations(text)
                    };
                }
                let text = text.trim();
                (!text.is_empty()).then(|| ChatExcerpt {
                    kind,
                    text: text.to_owned(),
                    truncated,
                })
            })
            .collect();
        Ok(Some(ChatReferencePreview {
            source: source.clone(),
            destination: destination.clone(),
            title: source_thread.title,
            messages,
        }))
    }
}
