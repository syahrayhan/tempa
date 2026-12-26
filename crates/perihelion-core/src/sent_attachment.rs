//! Local provenance for files selected in the composer. This is item metadata,
//! not part of the provider prompt or portable handoff.
use crate::{Item, ItemId, ItemKind, ItemStatus, ThreadId};
use serde::{Deserialize, Serialize};

pub const SENT_ATTACHMENTS_DETAIL_KEY: &str = "sent_attachments";
pub const SENT_ATTACHMENTS_LIMIT: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentRoot {
    Checkout,
    Pasted,
}

/// Identifies the original regular file without storing any of its contents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentVersion {
    pub device: u64,
    pub inode: u64,
    pub bytes: u64,
    pub modified: (i64, i64),
    pub changed: (i64, i64),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentAttachmentLocator {
    pub root: AttachmentRoot,
    pub relative_path: String,
    pub checkout_id: (u64, u64),
    pub directory_id: (u64, u64),
    pub original: AttachmentVersion,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentAttachment {
    pub name: String,
    pub locator: Option<SentAttachmentLocator>,
    /// The window a SnapShot pictured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured: Option<CapturedFrom>,
}

/// Shown on a sent picture: the app and its window's title.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedFrom {
    pub app_name: String,
    pub window_title: String,
    /// The whole source of the picture as JSON: its icon, and the text of the
    /// window for the card's popover and for copying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentAttachments {
    pub thread_id: ThreadId,
    pub message_id: ItemId,
    pub entries: Vec<SentAttachment>,
    pub more: usize,
}

impl SentAttachments {
    /// Drops the text and icons of captured windows from an item's detail.
    pub fn forget_sources(detail: &mut serde_json::Value) {
        let entries = detail
            .get_mut(SENT_ATTACHMENTS_DETAIL_KEY)
            .and_then(|sent| sent.get_mut("entries"))
            .and_then(|entries| entries.as_array_mut());
        for entry in entries.into_iter().flatten() {
            let captured = entry.get_mut("captured").and_then(|c| c.as_object_mut());
            captured.map(|captured| captured.remove("source"));
        }
    }

    /// Copied/forked history is visible text only. Neither a copied item nor
    /// an assistant/tool message has authority to open the original files.
    pub fn from_item(item: &Item, thread: &ThreadId) -> Option<Self> {
        if item.kind != ItemKind::UserMessage
            || item.status != ItemStatus::Completed
            || &item.thread_id != thread
        {
            return None;
        }
        let value = item.detail.as_ref()?.get(SENT_ATTACHMENTS_DETAIL_KEY)?;
        if value.get("entries")?.as_array()?.len() > SENT_ATTACHMENTS_LIMIT {
            return None;
        }
        let saved = Self::deserialize(value).ok()?;
        (&saved.thread_id == thread && saved.message_id == item.id).then_some(saved)
    }
}
